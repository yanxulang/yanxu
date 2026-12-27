//! 1.x 弃用登记与 V2 源码自动迁移引擎（`yanxu 迁移` / `yanxu 迁` / `yanxu migrate`）。

use crate::ast::{
    Expr, ExprKind, FieldDecl, InterpolationPart, LambdaBody, Literal, MatchArmBody, Parameter,
    Pattern, PatternKind, Stmt, StmtKind, TypeKind,
};
use crate::source::Span;
use crate::token::TokenKind;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticLevel {
    Note,
    Warning,
    Error,
}

impl DiagnosticLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Note => "提示",
            Self::Warning => "警告",
            Self::Error => "错误",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deprecation {
    pub id: &'static str,
    pub since: &'static str,
    pub removal: &'static str,
    pub level: DiagnosticLevel,
    pub old: &'static str,
    pub replacement: &'static str,
    pub message: &'static str,
}

pub const REGISTRY: &[Deprecation] = &[Deprecation {
    id: "YXD001",
    since: "0.9.0",
    removal: "2.0.0",
    level: DiagnosticLevel::Warning,
    old: "标准:csv",
    replacement: "标准:CSV",
    message: "标准模块名 csv 的小写兼容别名已弃用",
}];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub deprecation: &'static Deprecation,
    pub line: usize,
    pub column: usize,
    pub start: usize,
    pub end: usize,
}

impl Finding {
    pub fn render(&self, path: &str) -> String {
        format!(
            "{}[{}] {path}:{}:{}：{}；请改为“{}”（预计 {} 移除）",
            self.deprecation.level.label(),
            self.deprecation.id,
            self.line,
            self.column,
            self.deprecation.message,
            self.deprecation.replacement,
            self.deprecation.removal
        )
    }
}

pub fn analyze(source: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut offset = 0usize;
    for (line_index, line) in source.split_inclusive('\n').enumerate() {
        let content = line.strip_suffix('\n').unwrap_or(line);
        if content.trim_start().starts_with('引') {
            for deprecation in REGISTRY {
                for old in [
                    format!("「{}」", deprecation.old),
                    format!("“{}”", deprecation.old),
                    format!("\"{}\"", deprecation.old),
                ] {
                    if let Some(relative) = content.find(&old) {
                        let old_name = relative + old.find(deprecation.old).unwrap_or(0);
                        let start = offset + old_name;
                        findings.push(Finding {
                            deprecation,
                            line: line_index + 1,
                            column: content[..old_name].chars().count() + 1,
                            start,
                            end: start + deprecation.old.len(),
                        });
                    }
                }
            }
        }
        offset += line.len();
    }
    findings.sort_by_key(|finding| finding.start);
    findings
}

pub fn migrate(source: &str) -> (String, Vec<Finding>) {
    let findings = analyze(source);
    let mut migrated = source.to_owned();
    for finding in findings.iter().rev() {
        migrated.replace_range(finding.start..finding.end, finding.deprecation.replacement);
    }
    (migrated, findings)
}

/// V2 演进迁移报告中的单条发现或改写记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct V2MigrationItem {
    pub rule: &'static str,
    pub level: DiagnosticLevel,
    pub line: usize,
    pub column: usize,
    pub auto_fixable: bool,
    pub original: String,
    pub replacement: Option<String>,
    pub message: String,
}

impl V2MigrationItem {
    pub fn render(&self, path: &str) -> String {
        if let Some(replacement) = &self.replacement {
            format!(
                "{}[{}] {path}:{}:{}：{}（“{}” -> “{}”）",
                self.level.label(),
                self.rule,
                self.line,
                self.column,
                self.message,
                self.original,
                replacement
            )
        } else {
            format!(
                "{}[{}] {path}:{}:{}：{}",
                self.level.label(),
                self.rule,
                self.line,
                self.column,
                self.message
            )
        }
    }
}

/// 对单个源码文本执行 V2 迁移后的完整计划与结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2MigrationPlan {
    pub migrated: String,
    pub changed: bool,
    pub items: Vec<V2MigrationItem>,
}

impl V2MigrationPlan {
    pub fn has_auto_fixes(&self) -> bool {
        self.items.iter().any(|item| item.auto_fixable)
    }
}

/// 迁移引擎选项。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MigrateOptions {
    /// 启用 1.5 LTS + 2.0 双兼容模式：补全裸容器参数时使用 `数`/`文`/`理`/`任意`（不生成 2.0 专属 `整`/`浮`），
    /// 并跳过 2.0 专属 `否则若` 语法改写（`YXM003`），保证迁移后的库同时通过 `1.5.x LTS` 与 `2.0.x` 检查。
    pub compat_15: bool,
}

/// 仅分析源码中的 V2 迁移与建议项（不修改源码）。
pub fn analyze_v2(source: &str) -> Vec<V2MigrationItem> {
    migrate_v2(source).items
}

/// 对源码执行全部安全可重复的 V2 自动迁移，并返回改写结果及全部提示项。
pub fn migrate_v2(source: &str) -> V2MigrationPlan {
    migrate_v2_with_options(source, MigrateOptions::default())
}

/// 按给定选项执行 V2 源码迁移。
pub fn migrate_v2_with_options(source: &str, options: MigrateOptions) -> V2MigrationPlan {
    let mut current = source.to_owned();
    let mut items = Vec::new();

    // 1. YXD001：既有 1.x 弃用标准模块名迁移（标准:csv -> 标准:CSV）
    let (after_dep, dep_findings) = migrate(&current);
    for finding in dep_findings {
        items.push(V2MigrationItem {
            rule: finding.deprecation.id,
            level: finding.deprecation.level,
            line: finding.line,
            column: finding.column,
            auto_fixable: true,
            original: finding.deprecation.old.to_owned(),
            replacement: Some(finding.deprecation.replacement.to_owned()),
            message: finding.deprecation.message.to_owned(),
        });
    }
    current = after_dep;

    // 1.5. YXM006：自动重命名与 2.0 保留字冲突的 1.x 循环标志变量（如 `令 继续` -> `令 继续标志`），
    // 确保后续 AST 规则（YXM002 / YXM003）能够正常解析与迁移整卷源码。
    let (after_kw, kw_items) = rewrite_v2_keyword_identifiers(&current);
    items.extend(kw_items);
    current = after_kw;

    // 2. YXM002：裸容器类型（列 / 典）按初始化表达式或安全默认值自动参数化
    let (after_bare, bare_items) = rewrite_bare_containers(&current, options.compat_15);
    items.extend(bare_items);
    current = after_bare;

    // 2.5. YXM007：将 1.x 的 `类型(x) 等于/不等于 「数」` 改写为 1.x 与 2.0 双兼容的 `（x 是 数）` / `（非 （x 是 数））`
    let (after_num_ty, num_ty_items) = rewrite_numeric_type_checks(&current);
    items.extend(num_ty_items);
    current = after_num_ty;

    // 3. YXM003：展平 1.x 嵌套 `否则 / 若 ... 终 / 终` 为现代 `否则若`（双兼容模式下跳过以保持 1.5 语法兼容）
    if !options.compat_15 {
        let (after_else_if, else_if_items) = flatten_nested_else_if(&current);
        items.extend(else_if_items);
        current = after_else_if;
    }

    // 4. YXM004 / YXM005：1.x 兼容模块迁移建议（原生 整 / 位运算）
    items.extend(collect_v2_advisories(&current));

    items.sort_by_key(|item| (item.line, item.column, item.rule));
    let changed = current != source;
    V2MigrationPlan {
        migrated: current,
        changed,
        items,
    }
}

/// 递归收集路径下的 `.yx` 源码文件（支持单文件或目录，忽略构建与版本控制目录）。
pub fn collect_yx_files(path: &Path) -> Result<Vec<PathBuf>, String> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.is_dir() {
        return Err(format!("路径不存在或不可读：{}", path.display()));
    }
    let mut files = Vec::new();
    collect_yx_files_recursive(path, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_yx_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|err| format!("不能读取目录“{}”：{err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("遍历目录失败：{err}"))?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if matches!(
                name_str.as_ref(),
                ".git" | "target" | "node_modules" | ".yanxu" | ".yanbao"
            ) {
                continue;
            }
            collect_yx_files_recursive(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("yx") {
            out.push(path);
        }
    }
    Ok(())
}

/// 生成简洁的逐行差异文本，支持行数变化（如 `否则 / 若` 展平删除多余 `终` 行）。
pub fn render_diff(path: &str, before: &str, after: &str) -> String {
    if before == after {
        return String::new();
    }
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();
    let mut out = format!("--- {path}\n+++ {path}（迁移后）\n");

    let n = old_lines.len();
    let m = new_lines.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if old_lines[i] == new_lines[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut i = 0;
    let mut j = 0;
    while i < n && j < m {
        if old_lines[i] == new_lines[j] {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push_str(&format!("-{}\n", old_lines[i]));
            i += 1;
        } else {
            out.push_str(&format!("+{}\n", new_lines[j]));
            j += 1;
        }
    }
    while i < n {
        out.push_str(&format!("-{}\n", old_lines[i]));
        i += 1;
    }
    while j < m {
        out.push_str(&format!("+{}\n", new_lines[j]));
        j += 1;
    }
    out
}

struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (idx, byte) in source.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    fn byte_offset(&self, source: &str, line: usize, col: usize) -> Option<usize> {
        let line_idx = line.checked_sub(1)?;
        let start = *self.line_starts.get(line_idx)?;
        let line_end = self
            .line_starts
            .get(line_idx + 1)
            .copied()
            .unwrap_or(source.len());
        let slice = &source[start..line_end];
        let target_chars = col.checked_sub(1)?;
        if target_chars == 0 {
            return Some(start);
        }
        let mut chars = slice.char_indices();
        for _ in 0..target_chars {
            chars.next()?;
        }
        match chars.next() {
            Some((rel, _)) => Some(start + rel),
            None => Some(line_end),
        }
    }

    fn span_bytes(&self, source: &str, span: &Span) -> Option<(usize, usize)> {
        let start = self.byte_offset(source, span.line, span.column)?;
        let end = self.byte_offset(source, span.end_line, span.end_column)?;
        (start <= end && end <= source.len()).then_some((start, end))
    }

    fn line_bounds(&self, source: &str, line: usize) -> Option<(usize, usize)> {
        let line_idx = line.checked_sub(1)?;
        let start = *self.line_starts.get(line_idx)?;
        let end = self
            .line_starts
            .get(line_idx + 1)
            .copied()
            .unwrap_or(source.len());
        Some((start, end))
    }
}

struct TextEdit {
    start: usize,
    end: usize,
    replacement: String,
    item: V2MigrationItem,
}

fn rewrite_v2_keyword_identifiers(source: &str) -> (String, Vec<V2MigrationItem>) {
    let Ok(tokens) = crate::lexer::scan(source) else {
        return (source.to_owned(), Vec::new());
    };
    let line_index = LineIndex::new(source);
    let mut edits = Vec::new();

    for (kw_kind, kw_lexeme, primary_replacement, fallback_replacement) in [
        (TokenKind::Continue, "继续", "继续标志", "仍继标志"),
        (TokenKind::Break, "跳出", "跳出标志", "中止标志"),
    ] {
        // 仅当源码确实以 `令 <kw>` 或 `定 <kw>` 将其声明为变量时触发自动重命名，
        // 避免误伤 2.0 原生 `继续；` / `跳出；` 控制流语句。
        let declared_as_var = tokens.windows(2).any(|pair| {
            matches!(pair[0].kind, TokenKind::Let | TokenKind::Const) && pair[1].kind == kw_kind
        });
        if !declared_as_var {
            continue;
        }
        let replacement = if source.contains(primary_replacement) {
            fallback_replacement
        } else {
            primary_replacement
        };
        for (idx, tok) in tokens.iter().enumerate() {
            if tok.kind != kw_kind {
                continue;
            }
            let prev_is_stmt_boundary = idx == 0
                || matches!(
                    tokens[idx - 1].kind,
                    TokenKind::Semicolon
                        | TokenKind::Then
                        | TokenKind::Else
                        | TokenKind::End
                        | TokenKind::Catch
                        | TokenKind::Finally
                );
            let next_is_semicolon = tokens
                .get(idx + 1)
                .is_some_and(|next| next.kind == TokenKind::Semicolon);
            if prev_is_stmt_boundary && next_is_semicolon {
                continue;
            }
            let Some((start, end)) = line_index.span_bytes(source, &tok.span) else {
                continue;
            };
            if &source[start..end] != kw_lexeme {
                continue;
            }
            edits.push(TextEdit {
                start,
                end,
                replacement: replacement.to_owned(),
                item: V2MigrationItem {
                    rule: "YXM006",
                    level: DiagnosticLevel::Warning,
                    line: tok.line,
                    column: tok.column,
                    auto_fixable: true,
                    original: kw_lexeme.to_owned(),
                    replacement: Some(replacement.to_owned()),
                    message: format!(
                        "1.x 变量名“{kw_lexeme}”与 2.0 循环控制关键字冲突，已重命名为“{replacement}”"
                    ),
                },
            });
        }
    }

    if edits.is_empty() {
        return (source.to_owned(), Vec::new());
    }
    edits.sort_by_key(|edit| (edit.start, edit.end));
    edits.dedup_by(|a, b| a.start == b.start && a.end == b.end);

    let mut migrated = source.to_owned();
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits.iter().rev() {
        if edit.start <= edit.end && edit.end <= migrated.len() {
            migrated.replace_range(edit.start..edit.end, &edit.replacement);
        }
    }
    for edit in edits {
        items.push(edit.item);
    }
    if crate::parse(&migrated).is_ok() {
        (migrated, items)
    } else {
        (source.to_owned(), Vec::new())
    }
}

fn rewrite_bare_containers(source: &str, compat_15: bool) -> (String, Vec<V2MigrationItem>) {
    let Ok(statements) = crate::parse(source) else {
        return (source.to_owned(), Vec::new());
    };
    let line_index = LineIndex::new(source);
    let mut edits = Vec::new();
    for stmt in &statements {
        collect_bare_in_stmt(stmt, compat_15, source, &line_index, &mut edits);
    }
    if edits.is_empty() {
        return (source.to_owned(), Vec::new());
    }
    edits.sort_by_key(|edit| (edit.start, edit.end));
    edits.dedup_by(|a, b| a.start == b.start && a.end == b.end);

    let mut migrated = source.to_owned();
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits.iter().rev() {
        if edit.start <= edit.end && edit.end <= migrated.len() {
            migrated.replace_range(edit.start..edit.end, &edit.replacement);
        }
    }
    for edit in edits {
        items.push(edit.item);
    }
    if crate::parse(&migrated).is_ok() {
        (migrated, items)
    } else {
        (source.to_owned(), Vec::new())
    }
}

fn collect_bare_in_pattern(
    pattern: &Pattern,
    compat_15: bool,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    match &pattern.kind {
        PatternKind::WildcardTyped(tr) => {
            collect_bare_in_type_kind(&tr.kind, None, compat_15, source, line_index, edits);
        }
        PatternKind::Identifier { type_ref, .. } => {
            if let Some(tr) = type_ref {
                collect_bare_in_type_kind(&tr.kind, None, compat_15, source, line_index, edits);
            }
        }
        PatternKind::Tuple(items) | PatternKind::Or(items) => {
            for item in items {
                collect_bare_in_pattern(item, compat_15, source, line_index, edits);
            }
        }
        PatternKind::List {
            prefix,
            rest,
            suffix,
        } => {
            for item in prefix {
                collect_bare_in_pattern(item, compat_15, source, line_index, edits);
            }
            if let Some(rest) = rest {
                collect_bare_in_pattern(rest, compat_15, source, line_index, edits);
            }
            for item in suffix {
                collect_bare_in_pattern(item, compat_15, source, line_index, edits);
            }
        }
        PatternKind::Variant { args, .. } => {
            for arg in args {
                collect_bare_in_pattern(arg, compat_15, source, line_index, edits);
            }
        }
        PatternKind::Wildcard | PatternKind::Literal(_) => {}
    }
}

fn collect_bare_in_stmt(
    stmt: &Stmt,
    compat_15: bool,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    match &stmt.kind {
        StmtKind::Let {
            type_ref,
            value,
            mutable,
            ..
        } => {
            if let Some(tr) = type_ref {
                let init = (!*mutable).then_some(value);
                collect_bare_in_type_kind(&tr.kind, init, compat_15, source, line_index, edits);
            }
            collect_bare_in_expr(value, compat_15, source, line_index, edits);
        }
        StmtKind::Destructure { pattern, value, .. } => {
            collect_bare_in_pattern(pattern, compat_15, source, line_index, edits);
            collect_bare_in_expr(value, compat_15, source, line_index, edits);
        }
        StmtKind::Print(value) | StmtKind::Expression(value) | StmtKind::Throw(value) => {
            collect_bare_in_expr(value, compat_15, source, line_index, edits);
        }
        StmtKind::Set { target, value } | StmtKind::CompoundSet { target, value, .. } => {
            collect_bare_in_expr(target, compat_15, source, line_index, edits);
            collect_bare_in_expr(value, compat_15, source, line_index, edits);
        }
        StmtKind::If {
            condition,
            then_branch,
            else_if_branches,
            else_branch,
        } => {
            collect_bare_in_expr(condition, compat_15, source, line_index, edits);
            for s in then_branch {
                collect_bare_in_stmt(s, compat_15, source, line_index, edits);
            }
            for (cond, body) in else_if_branches {
                collect_bare_in_expr(cond, compat_15, source, line_index, edits);
                for s in body {
                    collect_bare_in_stmt(s, compat_15, source, line_index, edits);
                }
            }
            for s in else_branch {
                collect_bare_in_stmt(s, compat_15, source, line_index, edits);
            }
        }
        StmtKind::Match { subject, arms } => {
            collect_bare_in_expr(subject, compat_15, source, line_index, edits);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_bare_in_expr(guard, compat_15, source, line_index, edits);
                }
                match &arm.body {
                    MatchArmBody::Expr(expr) => {
                        collect_bare_in_expr(expr, compat_15, source, line_index, edits)
                    }
                    MatchArmBody::Stmt(s) => {
                        collect_bare_in_stmt(s, compat_15, source, line_index, edits)
                    }
                    MatchArmBody::Block(stmts) => {
                        for s in stmts {
                            collect_bare_in_stmt(s, compat_15, source, line_index, edits);
                        }
                    }
                }
            }
        }
        StmtKind::While { condition, body } => {
            collect_bare_in_expr(condition, compat_15, source, line_index, edits);
            for s in body {
                collect_bare_in_stmt(s, compat_15, source, line_index, edits);
            }
        }
        StmtKind::For {
            type_ref,
            iterable,
            body,
            ..
        } => {
            if let Some(tr) = type_ref {
                collect_bare_in_type_kind(&tr.kind, None, compat_15, source, line_index, edits);
            }
            collect_bare_in_expr(iterable, compat_15, source, line_index, edits);
            for s in body {
                collect_bare_in_stmt(s, compat_15, source, line_index, edits);
            }
        }
        StmtKind::Try {
            try_branch,
            catch_branch,
            finally_branch,
            ..
        } => {
            for s in try_branch {
                collect_bare_in_stmt(s, compat_15, source, line_index, edits);
            }
            for s in catch_branch {
                collect_bare_in_stmt(s, compat_15, source, line_index, edits);
            }
            if let Some(finally_stmts) = finally_branch {
                for s in finally_stmts {
                    collect_bare_in_stmt(s, compat_15, source, line_index, edits);
                }
            }
        }
        StmtKind::Return(Some(expr)) => {
            collect_bare_in_expr(expr, compat_15, source, line_index, edits)
        }
        StmtKind::Function {
            params,
            return_type,
            body,
            ..
        } => {
            collect_bare_in_params(params, compat_15, source, line_index, edits);
            if let Some(ret) = return_type {
                collect_bare_in_type_kind(&ret.kind, None, compat_15, source, line_index, edits);
            }
            for s in body {
                collect_bare_in_stmt(s, compat_15, source, line_index, edits);
            }
        }
        StmtKind::Class {
            superclass_args,
            protocol_args,
            fields,
            methods,
            ..
        } => {
            for tr in superclass_args {
                collect_bare_in_type_kind(&tr.kind, None, compat_15, source, line_index, edits);
            }
            for args in protocol_args {
                for tr in args {
                    collect_bare_in_type_kind(&tr.kind, None, compat_15, source, line_index, edits);
                }
            }
            collect_bare_in_fields(fields, compat_15, source, line_index, edits);
            for m in methods {
                collect_bare_in_stmt(m, compat_15, source, line_index, edits);
            }
        }
        StmtKind::Enum {
            variants, methods, ..
        } => {
            for variant in variants {
                for field in &variant.fields {
                    collect_bare_in_type_kind(
                        &field.type_ref.kind,
                        None,
                        compat_15,
                        source,
                        line_index,
                        edits,
                    );
                }
            }
            for m in methods {
                collect_bare_in_stmt(m, compat_15, source, line_index, edits);
            }
        }
        StmtKind::Protocol {
            fields, methods, ..
        } => {
            collect_bare_in_fields(fields, compat_15, source, line_index, edits);
            for m in methods {
                collect_bare_in_stmt(m, compat_15, source, line_index, edits);
            }
        }
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::ImportMembers { .. } => {}
    }
}

fn collect_bare_in_params(
    params: &[Parameter],
    compat_15: bool,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    for param in params {
        if let Some(tr) = &param.type_ref {
            collect_bare_in_type_kind(
                &tr.kind,
                param.default.as_ref(),
                compat_15,
                source,
                line_index,
                edits,
            );
        }
        if let Some(default) = &param.default {
            collect_bare_in_expr(default, compat_15, source, line_index, edits);
        }
    }
}

fn collect_bare_in_fields(
    fields: &[FieldDecl],
    compat_15: bool,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    for field in fields {
        let init = if field.readonly {
            field.initial.as_ref()
        } else {
            None
        };
        collect_bare_in_type_kind(
            &field.type_ref.kind,
            init,
            compat_15,
            source,
            line_index,
            edits,
        );
        if let Some(initial) = &field.initial {
            collect_bare_in_expr(initial, compat_15, source, line_index, edits);
        }
    }
}

fn collect_bare_in_expr(
    expr: &Expr,
    compat_15: bool,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    match &expr.kind {
        ExprKind::StringInterpolation(parts) => {
            for part in parts {
                if let InterpolationPart::Expr(inner) = part {
                    collect_bare_in_expr(inner, compat_15, source, line_index, edits);
                }
            }
        }
        ExprKind::List(items) | ExprKind::Tuple(items) => {
            for item in items {
                collect_bare_in_expr(item, compat_15, source, line_index, edits);
            }
        }
        ExprKind::Map(entries) => {
            for (k, v) in entries {
                collect_bare_in_expr(k, compat_15, source, line_index, edits);
                collect_bare_in_expr(v, compat_15, source, line_index, edits);
            }
        }
        ExprKind::Unary { right, .. } | ExprKind::Await { task: right } => {
            collect_bare_in_expr(right, compat_15, source, line_index, edits);
        }
        ExprKind::Binary { left, right, .. } => {
            collect_bare_in_expr(left, compat_15, source, line_index, edits);
            collect_bare_in_expr(right, compat_15, source, line_index, edits);
        }
        // Runtime `值 是 列` / `值 是 典` checks remain valid in V2; only recurse into `value`.
        ExprKind::TypeTest { value, .. } => {
            collect_bare_in_expr(value, compat_15, source, line_index, edits);
        }
        ExprKind::TypeApply { target, type_args } => {
            collect_bare_in_expr(target, compat_15, source, line_index, edits);
            for arg in type_args {
                collect_bare_in_type_kind(&arg.kind, None, compat_15, source, line_index, edits);
            }
        }
        ExprKind::Call { callee, arguments } => {
            collect_bare_in_expr(callee, compat_15, source, line_index, edits);
            for arg in arguments {
                collect_bare_in_expr(arg, compat_15, source, line_index, edits);
            }
        }
        ExprKind::Get { object, .. } => {
            collect_bare_in_expr(object, compat_15, source, line_index, edits)
        }
        ExprKind::Index { object, index } => {
            collect_bare_in_expr(object, compat_15, source, line_index, edits);
            collect_bare_in_expr(index, compat_15, source, line_index, edits);
        }
        ExprKind::Slice { object, start, end } => {
            collect_bare_in_expr(object, compat_15, source, line_index, edits);
            if let Some(s) = start {
                collect_bare_in_expr(s, compat_15, source, line_index, edits);
            }
            if let Some(e) = end {
                collect_bare_in_expr(e, compat_15, source, line_index, edits);
            }
        }
        ExprKind::Lambda {
            params,
            return_type,
            body,
            ..
        } => {
            collect_bare_in_params(params, compat_15, source, line_index, edits);
            if let Some(ret) = return_type {
                collect_bare_in_type_kind(&ret.kind, None, compat_15, source, line_index, edits);
            }
            match body {
                LambdaBody::Expr(inner) => {
                    collect_bare_in_expr(inner, compat_15, source, line_index, edits)
                }
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        collect_bare_in_stmt(s, compat_15, source, line_index, edits);
                    }
                }
            }
        }
        ExprKind::Match { subject, arms } => {
            collect_bare_in_expr(subject, compat_15, source, line_index, edits);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_bare_in_expr(guard, compat_15, source, line_index, edits);
                }
                match &arm.body {
                    MatchArmBody::Expr(inner) => {
                        collect_bare_in_expr(inner, compat_15, source, line_index, edits)
                    }
                    MatchArmBody::Stmt(s) => {
                        collect_bare_in_stmt(s, compat_15, source, line_index, edits)
                    }
                    MatchArmBody::Block(stmts) => {
                        for s in stmts {
                            collect_bare_in_stmt(s, compat_15, source, line_index, edits);
                        }
                    }
                }
            }
        }
        ExprKind::Literal(_) | ExprKind::Variable(_) | ExprKind::This | ExprKind::Super { .. } => {}
    }
}

fn collect_bare_in_type_kind(
    kind: &TypeKind,
    init_expr: Option<&Expr>,
    compat_15: bool,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    match kind {
        TypeKind::Named(path) => {
            let Some(name) = path.single_name() else {
                return;
            };
            if name != "列" && name != "典" {
                return;
            }
            let Some((start, end)) = line_index.span_bytes(source, &path.span) else {
                return;
            };
            if &source[start..end] != name {
                return;
            }
            let replacement = if name == "列" {
                infer_list_annotation(init_expr, compat_15)
            } else {
                infer_map_annotation(init_expr, compat_15)
            };
            edits.push(TextEdit {
                start,
                end,
                replacement: replacement.clone(),
                item: V2MigrationItem {
                    rule: "YXM002",
                    level: DiagnosticLevel::Warning,
                    line: path.span.line,
                    column: path.span.column,
                    auto_fixable: true,
                    original: name.to_owned(),
                    replacement: Some(replacement),
                    message: format!("裸容器类型“{name}”在 2.0 中须显式参数化"),
                },
            });
        }
        TypeKind::Union(variants) => {
            for v in variants {
                collect_bare_in_type_kind(v, None, compat_15, source, line_index, edits);
            }
        }
        TypeKind::Nullable(inner) => {
            collect_bare_in_type_kind(inner, init_expr, compat_15, source, line_index, edits);
        }
        TypeKind::Generic { arguments, .. } => {
            for arg in arguments {
                collect_bare_in_type_kind(arg, None, compat_15, source, line_index, edits);
            }
        }
        TypeKind::Function { parameters, result } => {
            for p in parameters {
                collect_bare_in_type_kind(p, None, compat_15, source, line_index, edits);
            }
            collect_bare_in_type_kind(result, None, compat_15, source, line_index, edits);
        }
    }
}

fn infer_list_annotation(init_expr: Option<&Expr>, compat_15: bool) -> String {
    if let Some(expr) = init_expr
        && let ExprKind::List(items) = &expr.kind
        && !items.is_empty()
        && let Some(elem) = infer_union_expr_type(items, compat_15, 2)
    {
        return format!("列<{elem}>");
    }
    "列<任意>".to_owned()
}

fn infer_map_annotation(init_expr: Option<&Expr>, compat_15: bool) -> String {
    if let Some(expr) = init_expr
        && let ExprKind::Map(entries) = &expr.kind
        && !entries.is_empty()
    {
        let keys: Vec<Expr> = entries.iter().map(|(k, _)| k.clone()).collect();
        let vals: Vec<Expr> = entries.iter().map(|(_, v)| v.clone()).collect();
        let key_ty = infer_union_expr_type(&keys, compat_15, 1).unwrap_or_else(|| "文".to_owned());
        let val_ty =
            infer_union_expr_type(&vals, compat_15, 1).unwrap_or_else(|| "任意".to_owned());
        return format!("典<{key_ty}，{val_ty}>");
    }
    "典<文，任意>".to_owned()
}

fn infer_union_expr_type(exprs: &[Expr], compat_15: bool, max_variants: usize) -> Option<String> {
    let mut types = Vec::new();
    for expr in exprs {
        let ty = infer_simple_expr_type(expr, compat_15)?;
        if !types.contains(&ty) {
            types.push(ty);
        }
    }
    if types.is_empty() {
        return None;
    }
    if types.contains(&"整".to_owned()) && types.contains(&"浮".to_owned()) {
        types.retain(|t| t != "整" && t != "浮");
        if !types.contains(&"数".to_owned()) {
            types.push("数".to_owned());
        }
    }
    if types.len() > max_variants {
        return None;
    }
    Some(types.join("|"))
}

fn infer_simple_expr_type(expr: &Expr, compat_15: bool) -> Option<String> {
    match &expr.kind {
        ExprKind::Literal(Literal::Int(_)) => Some(if compat_15 { "数" } else { "整" }.to_owned()),
        ExprKind::Literal(Literal::Number(_)) => {
            Some(if compat_15 { "数" } else { "浮" }.to_owned())
        }
        ExprKind::Literal(Literal::String(_)) | ExprKind::StringInterpolation(_) => {
            Some("文".to_owned())
        }
        ExprKind::Literal(Literal::Bool(_)) => Some("理".to_owned()),
        ExprKind::Literal(Literal::Nil) => Some("空".to_owned()),
        ExprKind::Unary {
            operator: TokenKind::Minus,
            right,
        } => match &right.kind {
            ExprKind::Literal(Literal::Int(_)) => {
                Some(if compat_15 { "数" } else { "整" }.to_owned())
            }
            ExprKind::Literal(Literal::Number(_)) => {
                Some(if compat_15 { "数" } else { "浮" }.to_owned())
            }
            _ => None,
        },
        ExprKind::Tuple(items) if !items.is_empty() => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(infer_simple_expr_type(item, compat_15)?);
            }
            Some(format!("元<{}>", parts.join("，")))
        }
        // 不递归推导嵌套 `列`/`典` 字面量，避免容器不变性导致异构嵌套结构误报类型不匹配。
        _ => None,
    }
}

fn rewrite_numeric_type_checks(source: &str) -> (String, Vec<V2MigrationItem>) {
    let Ok(statements) = crate::parse(source) else {
        return (source.to_owned(), Vec::new());
    };
    let line_index = LineIndex::new(source);
    let mut edits = Vec::new();
    for stmt in &statements {
        collect_num_type_checks_in_stmt(stmt, source, &line_index, &mut edits);
    }
    if edits.is_empty() {
        return (source.to_owned(), Vec::new());
    }
    edits.sort_by_key(|edit| (edit.start, edit.end));
    edits.dedup_by(|a, b| a.start == b.start && a.end == b.end);

    let mut migrated = source.to_owned();
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits.iter().rev() {
        if edit.start <= edit.end && edit.end <= migrated.len() {
            migrated.replace_range(edit.start..edit.end, &edit.replacement);
        }
    }
    for edit in edits {
        items.push(edit.item);
    }
    if crate::parse(&migrated).is_ok() {
        (migrated, items)
    } else {
        (source.to_owned(), Vec::new())
    }
}

fn extract_typeof_arg(expr: &Expr) -> Option<&Expr> {
    if let ExprKind::Call { callee, arguments } = &expr.kind
        && let ExprKind::Variable(name) = &callee.kind
        && name == "类型"
        && arguments.len() == 1
    {
        return Some(&arguments[0]);
    }
    None
}

fn is_number_type_name_literal(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Literal(Literal::String(s)) if s == "数")
}

fn collect_num_type_checks_in_stmt(
    stmt: &Stmt,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    match &stmt.kind {
        StmtKind::Let { value, .. }
        | StmtKind::Destructure { value, .. }
        | StmtKind::Print(value)
        | StmtKind::Expression(value)
        | StmtKind::Throw(value)
        | StmtKind::Return(Some(value)) => {
            collect_num_type_checks_in_expr(value, source, line_index, edits);
        }
        StmtKind::Set { target, value } | StmtKind::CompoundSet { target, value, .. } => {
            collect_num_type_checks_in_expr(target, source, line_index, edits);
            collect_num_type_checks_in_expr(value, source, line_index, edits);
        }
        StmtKind::If {
            condition,
            then_branch,
            else_if_branches,
            else_branch,
        } => {
            collect_num_type_checks_in_expr(condition, source, line_index, edits);
            for s in then_branch {
                collect_num_type_checks_in_stmt(s, source, line_index, edits);
            }
            for (cond, body) in else_if_branches {
                collect_num_type_checks_in_expr(cond, source, line_index, edits);
                for s in body {
                    collect_num_type_checks_in_stmt(s, source, line_index, edits);
                }
            }
            for s in else_branch {
                collect_num_type_checks_in_stmt(s, source, line_index, edits);
            }
        }
        StmtKind::Match { subject, arms } => {
            collect_num_type_checks_in_expr(subject, source, line_index, edits);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_num_type_checks_in_expr(guard, source, line_index, edits);
                }
                match &arm.body {
                    MatchArmBody::Expr(e) => {
                        collect_num_type_checks_in_expr(e, source, line_index, edits)
                    }
                    MatchArmBody::Stmt(s) => {
                        collect_num_type_checks_in_stmt(s, source, line_index, edits)
                    }
                    MatchArmBody::Block(stmts) => {
                        for s in stmts {
                            collect_num_type_checks_in_stmt(s, source, line_index, edits);
                        }
                    }
                }
            }
        }
        StmtKind::While { condition, body } => {
            collect_num_type_checks_in_expr(condition, source, line_index, edits);
            for s in body {
                collect_num_type_checks_in_stmt(s, source, line_index, edits);
            }
        }
        StmtKind::For { iterable, body, .. } => {
            collect_num_type_checks_in_expr(iterable, source, line_index, edits);
            for s in body {
                collect_num_type_checks_in_stmt(s, source, line_index, edits);
            }
        }
        StmtKind::Try {
            try_branch,
            catch_branch,
            finally_branch,
            ..
        } => {
            for s in try_branch {
                collect_num_type_checks_in_stmt(s, source, line_index, edits);
            }
            for s in catch_branch {
                collect_num_type_checks_in_stmt(s, source, line_index, edits);
            }
            if let Some(stmts) = finally_branch {
                for s in stmts {
                    collect_num_type_checks_in_stmt(s, source, line_index, edits);
                }
            }
        }
        StmtKind::Function { params, body, .. } => {
            for p in params {
                if let Some(default) = &p.default {
                    collect_num_type_checks_in_expr(default, source, line_index, edits);
                }
            }
            for s in body {
                collect_num_type_checks_in_stmt(s, source, line_index, edits);
            }
        }
        StmtKind::Class {
            fields, methods, ..
        }
        | StmtKind::Protocol {
            fields, methods, ..
        } => {
            for f in fields {
                if let Some(init) = &f.initial {
                    collect_num_type_checks_in_expr(init, source, line_index, edits);
                }
            }
            for m in methods {
                collect_num_type_checks_in_stmt(m, source, line_index, edits);
            }
        }
        StmtKind::Enum { methods, .. } => {
            for m in methods {
                collect_num_type_checks_in_stmt(m, source, line_index, edits);
            }
        }
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import { .. }
        | StmtKind::ImportMembers { .. } => {}
    }
}

fn collect_num_type_checks_in_expr(
    expr: &Expr,
    source: &str,
    line_index: &LineIndex,
    edits: &mut Vec<TextEdit>,
) {
    match &expr.kind {
        ExprKind::Binary {
            operator,
            left,
            right,
        } => {
            if matches!(operator, TokenKind::EqualEqual | TokenKind::BangEqual) {
                let target_arg = if let Some(arg) = extract_typeof_arg(left)
                    && is_number_type_name_literal(right)
                {
                    Some(arg)
                } else if let Some(arg) = extract_typeof_arg(right)
                    && is_number_type_name_literal(left)
                {
                    Some(arg)
                } else {
                    None
                };
                if let Some(arg) = target_arg
                    && let Some((start, end)) = line_index.span_bytes(source, &expr.span)
                    && let Some((arg_start, arg_end)) = line_index.span_bytes(source, &arg.span)
                {
                    let original = source[start..end].to_owned();
                    let arg_src = &source[arg_start..arg_end];
                    let replacement = if matches!(operator, TokenKind::EqualEqual) {
                        format!("（{arg_src} 是 数）")
                    } else {
                        format!("（非 （{arg_src} 是 数））")
                    };
                    edits.push(TextEdit {
                        start,
                        end,
                        replacement: replacement.clone(),
                        item: V2MigrationItem {
                            rule: "YXM007",
                            level: DiagnosticLevel::Warning,
                            line: expr.span.line,
                            column: expr.span.column,
                            auto_fixable: true,
                            original,
                            replacement: Some(replacement),
                            message: "2.0 中整数的 类型() 返回“整”而非“数”，已改写为 1.x/2.0 双兼容的“是 数”判断".to_owned(),
                        },
                    });
                    return;
                }
            }
            collect_num_type_checks_in_expr(left, source, line_index, edits);
            collect_num_type_checks_in_expr(right, source, line_index, edits);
        }
        ExprKind::StringInterpolation(parts) => {
            for part in parts {
                if let InterpolationPart::Expr(inner) = part {
                    collect_num_type_checks_in_expr(inner, source, line_index, edits);
                }
            }
        }
        ExprKind::List(items) | ExprKind::Tuple(items) => {
            for item in items {
                collect_num_type_checks_in_expr(item, source, line_index, edits);
            }
        }
        ExprKind::Map(entries) => {
            for (k, v) in entries {
                collect_num_type_checks_in_expr(k, source, line_index, edits);
                collect_num_type_checks_in_expr(v, source, line_index, edits);
            }
        }
        ExprKind::Unary { right, .. } | ExprKind::Await { task: right } => {
            collect_num_type_checks_in_expr(right, source, line_index, edits);
        }
        ExprKind::TypeTest { value, .. } => {
            collect_num_type_checks_in_expr(value, source, line_index, edits);
        }
        ExprKind::TypeApply { target, .. } => {
            collect_num_type_checks_in_expr(target, source, line_index, edits);
        }
        ExprKind::Call { callee, arguments } => {
            collect_num_type_checks_in_expr(callee, source, line_index, edits);
            for arg in arguments {
                collect_num_type_checks_in_expr(arg, source, line_index, edits);
            }
        }
        ExprKind::Get { object, .. } => {
            collect_num_type_checks_in_expr(object, source, line_index, edits);
        }
        ExprKind::Index { object, index } => {
            collect_num_type_checks_in_expr(object, source, line_index, edits);
            collect_num_type_checks_in_expr(index, source, line_index, edits);
        }
        ExprKind::Slice { object, start, end } => {
            collect_num_type_checks_in_expr(object, source, line_index, edits);
            if let Some(s) = start {
                collect_num_type_checks_in_expr(s, source, line_index, edits);
            }
            if let Some(e) = end {
                collect_num_type_checks_in_expr(e, source, line_index, edits);
            }
        }
        ExprKind::Lambda { params, body, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    collect_num_type_checks_in_expr(d, source, line_index, edits);
                }
            }
            match body {
                LambdaBody::Expr(inner) => {
                    collect_num_type_checks_in_expr(inner, source, line_index, edits);
                }
                LambdaBody::Block(stmts) => {
                    for s in stmts {
                        collect_num_type_checks_in_stmt(s, source, line_index, edits);
                    }
                }
            }
        }
        ExprKind::Match { subject, arms } => {
            collect_num_type_checks_in_expr(subject, source, line_index, edits);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_num_type_checks_in_expr(g, source, line_index, edits);
                }
                match &arm.body {
                    MatchArmBody::Expr(e) => {
                        collect_num_type_checks_in_expr(e, source, line_index, edits);
                    }
                    MatchArmBody::Stmt(s) => {
                        collect_num_type_checks_in_stmt(s, source, line_index, edits);
                    }
                    MatchArmBody::Block(stmts) => {
                        for s in stmts {
                            collect_num_type_checks_in_stmt(s, source, line_index, edits);
                        }
                    }
                }
            }
        }
        ExprKind::Literal(_) | ExprKind::Variable(_) | ExprKind::This | ExprKind::Super { .. } => {}
    }
}

fn flatten_nested_else_if(source: &str) -> (String, Vec<V2MigrationItem>) {
    let mut current = source.to_owned();
    let mut items = Vec::new();
    for _ in 0..32 {
        let Some((next, item)) = flatten_one_nested_else_if(&current) else {
            break;
        };
        items.push(item);
        current = next;
    }
    (current, items)
}

fn flatten_one_nested_else_if(source: &str) -> Option<(String, V2MigrationItem)> {
    let statements = crate::parse(source).ok()?;
    let tokens = crate::lexer::scan(source).ok()?;
    let line_index = LineIndex::new(source);
    let (outer_span, inner_span) = find_first_nested_else_if(&statements)?;
    let (outer_start, outer_end) = line_index.span_bytes(source, &outer_span)?;
    let (inner_start, inner_end) = line_index.span_bytes(source, &inner_span)?;

    // Locate the `否则` token immediately preceding `inner_span` inside `outer_span`.
    let mut else_token_bytes: Option<(usize, usize, usize, usize)> = None;
    let mut outer_end_token_bytes: Option<(usize, usize, usize)> = None;
    for tok in &tokens {
        let Some((ts, te)) = line_index.span_bytes(source, &tok.span) else {
            continue;
        };
        if ts < outer_start || te > outer_end {
            continue;
        }
        if matches!(tok.kind, TokenKind::Else) && te <= inner_start {
            else_token_bytes = Some((ts, te, tok.line, tok.column));
        }
        if matches!(tok.kind, TokenKind::End) && ts >= inner_end {
            outer_end_token_bytes = Some((ts, te, tok.line));
        }
    }
    let (else_start, else_end, else_line, else_col) = else_token_bytes?;
    let (end_start, end_end, end_line) = outer_end_token_bytes?;

    // Ensure there are no comments or non-whitespace tokens between `否则` and inner `若`,
    // nor between inner `终` and outer `终`.
    let between_else_if = &source[else_end..inner_start];
    if !between_else_if.chars().all(char::is_whitespace) {
        return None;
    }
    let between_ends = &source[inner_end..end_start];
    if !between_ends
        .chars()
        .all(|c| c.is_whitespace() || c == ';' || c == '；')
    {
        return None;
    }
    // Verify the outer `终` occupies its own line without trailing comments.
    let (end_line_start, end_line_end) = line_index.line_bounds(source, end_line)?;
    let before_end_on_line = &source[end_line_start..end_start];
    let after_end_on_line = &source[end_end..end_line_end];
    if !before_end_on_line.chars().all(char::is_whitespace)
        || !after_end_on_line
            .chars()
            .all(|c| c.is_whitespace() || c == ';' || c == '；')
    {
        return None;
    }
    if !source[inner_start..].starts_with('若') {
        return None;
    }
    let if_char_len = '若'.len_utf8();

    // Build rewritten text:
    // 1) prefix before `否则` + `"否则若"` + remainder of inner `if` header line
    // 2) dedent lines inside inner `if` (from inner_span.line + 1 through inner_span.end_line)
    // 3) skip the redundant outer `终` line
    // 4) suffix after outer `终` line
    let mut candidate = String::with_capacity(source.len());
    candidate.push_str(&source[..else_start]);
    candidate.push_str("否则若");
    let (_, inner_header_line_end) = line_index.line_bounds(source, inner_span.line)?;
    let header_rest_start = inner_start + if_char_len;
    let header_rest_end = inner_header_line_end.min(end_line_start);
    candidate.push_str(&source[header_rest_start..header_rest_end]);

    if inner_span.end_line > inner_span.line {
        for line_no in (inner_span.line + 1)..=inner_span.end_line {
            if line_no >= end_line {
                break;
            }
            let (ls, le) = line_index.line_bounds(source, line_no)?;
            let slice = &source[ls..le];
            if let Some(stripped) = slice.strip_prefix("    ") {
                candidate.push_str(stripped);
            } else if let Some(stripped) = slice.strip_prefix('\t') {
                candidate.push_str(stripped);
            } else {
                candidate.push_str(slice);
            }
        }
    }
    // Preserve any blank lines strictly between inner_span.end_line and end_line.
    if inner_span.end_line + 1 < end_line {
        let (gap_start, _) = line_index.line_bounds(source, inner_span.end_line + 1)?;
        candidate.push_str(&source[gap_start..end_line_start]);
    }
    candidate.push_str(&source[end_line_end..]);

    // Safety check: rewritten file must still parse cleanly!
    if crate::parse(&candidate).is_err() {
        return None;
    }

    Some((
        candidate,
        V2MigrationItem {
            rule: "YXM003",
            level: DiagnosticLevel::Note,
            line: else_line,
            column: else_col,
            auto_fixable: true,
            original: "否则 / 若".to_owned(),
            replacement: Some("否则若".to_owned()),
            message: "嵌套的“否则 / 若”可展平为现代“否则若”分支".to_owned(),
        },
    ))
}

fn find_first_nested_else_if(stmts: &[Stmt]) -> Option<(Span, Span)> {
    for stmt in stmts {
        if let Some(found) = find_nested_else_if_in_stmt(stmt) {
            return Some(found);
        }
    }
    None
}

fn find_nested_else_if_in_stmt(stmt: &Stmt) -> Option<(Span, Span)> {
    match &stmt.kind {
        StmtKind::If {
            then_branch,
            else_if_branches,
            else_branch,
            ..
        } => {
            if else_branch.len() == 1 && matches!(else_branch[0].kind, StmtKind::If { .. }) {
                return Some((stmt.span.clone(), else_branch[0].span.clone()));
            }
            if let Some(found) = find_first_nested_else_if(then_branch) {
                return Some(found);
            }
            for (_, body) in else_if_branches {
                if let Some(found) = find_first_nested_else_if(body) {
                    return Some(found);
                }
            }
            find_first_nested_else_if(else_branch)
        }
        StmtKind::While { body, .. }
        | StmtKind::For { body, .. }
        | StmtKind::Function { body, .. } => find_first_nested_else_if(body),
        StmtKind::Try {
            try_branch,
            catch_branch,
            finally_branch,
            ..
        } => find_first_nested_else_if(try_branch)
            .or_else(|| find_first_nested_else_if(catch_branch))
            .or_else(|| {
                finally_branch
                    .as_deref()
                    .and_then(find_first_nested_else_if)
            }),
        StmtKind::Class { methods, .. } | StmtKind::Enum { methods, .. } => {
            find_first_nested_else_if(methods)
        }
        StmtKind::Match { arms, .. } => {
            for arm in arms {
                match &arm.body {
                    MatchArmBody::Stmt(s) => {
                        if let Some(found) = find_nested_else_if_in_stmt(s) {
                            return Some(found);
                        }
                    }
                    MatchArmBody::Block(stmts) => {
                        if let Some(found) = find_first_nested_else_if(stmts) {
                            return Some(found);
                        }
                    }
                    MatchArmBody::Expr(_) => {}
                }
            }
            None
        }
        _ => None,
    }
}

fn collect_v2_advisories(source: &str) -> Vec<V2MigrationItem> {
    let Ok(statements) = crate::parse(source) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for stmt in &statements {
        let path = match &stmt.kind {
            StmtKind::Import { path, .. } | StmtKind::ImportMembers { path, .. } => path.as_str(),
            _ => continue,
        };
        if path == "标准:整64" {
            items.push(V2MigrationItem {
                rule: "YXM004",
                level: DiagnosticLevel::Note,
                line: stmt.span.line,
                column: stmt.span.column,
                auto_fixable: false,
                original: "标准:整64".to_owned(),
                replacement: None,
                message: "言序 2.0 已内置原生 64 位整数“整”与精确“整除”，有符号算术热点可逐步迁移至原生“整”（若依赖 64 位回绕或无符号语义可保留 标准:整64）".to_owned(),
            });
        } else if path == "标准:位运算" {
            items.push(V2MigrationItem {
                rule: "YXM005",
                level: DiagnosticLevel::Note,
                line: stmt.span.line,
                column: stmt.span.column,
                auto_fixable: false,
                original: "标准:位运算".to_owned(),
                replacement: None,
                message: "言序 2.0 已内置原生 64 位位运算符（& | ^ ~ << >> >>>），可直接替代 标准:位运算 包装调用".to_owned(),
            });
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_migrates_deprecated_names_in_import_statements() {
        let source = "定 文本 为「标准:csv」；\n引「标准:csv」为 表；\n";
        let (migrated, findings) = migrate(source);
        assert_eq!(findings.len(), 1);
        assert!(migrated.contains("定 文本 为「标准:csv」"));
        assert!(migrated.contains("引「标准:CSV」为 表"));
        assert_eq!(findings[0].deprecation.id, "YXD001");
    }

    #[test]
    fn v2_migrates_bare_containers_flattens_else_if_and_emits_advisories_idempotently() {
        let source = r#"引「标准:csv」为 表；
引「标准:整64」为 整64；
引「标准:位运算」为 位运算；
定 名录：列 为【「子路」，「颜回」】；
令 成绩：典 为 {「子路」：95，「颜回」：98}；
法 加工（入：列）：典 则
    归 {「原」：入}；
终
若 成绩【「子路」】 大于 90 则
    言 「优」；
否则
    若 成绩【「子路」】 大于 60 则
        言 「良」；
    否则
        言 「待提升」；
    终
终
定 检查：理 为 名录 是 列；
"#;
        let first = migrate_v2(source);
        assert!(first.changed);
        assert!(first.migrated.contains("引「标准:CSV」为 表；"));
        assert!(
            first
                .migrated
                .contains("定 名录：列<文> 为【「子路」，「颜回」】；")
        );
        assert!(
            first
                .migrated
                .contains("令 成绩：典<文，任意> 为 {「子路」：95，「颜回」：98}；")
        );
        assert!(
            first
                .migrated
                .contains("法 加工（入：列<任意>）：典<文，任意> 则")
        );
        assert!(
            first
                .migrated
                .contains("否则若 成绩【「子路」】 大于 60 则")
        );
        // Runtime type test `名录 是 列` MUST stay untouched.
        assert!(first.migrated.contains("定 检查：理 为 名录 是 列；"));
        assert!(first.items.iter().any(|i| i.rule == "YXD001"));
        assert!(first.items.iter().any(|i| i.rule == "YXM002"));
        assert!(first.items.iter().any(|i| i.rule == "YXM003"));
        assert!(
            first
                .items
                .iter()
                .any(|i| i.rule == "YXM004" && !i.auto_fixable)
        );
        assert!(
            first
                .items
                .iter()
                .any(|i| i.rule == "YXM005" && !i.auto_fixable)
        );

        // Second pass must be 100% idempotent with zero auto-fixable items left.
        let second = migrate_v2(&first.migrated);
        assert!(!second.changed);
        assert!(!second.has_auto_fixes());
        assert_eq!(second.migrated, first.migrated);
    }

    #[test]
    fn migrates_for_loop_annotations_nested_maps_and_compat_15_mode() {
        let source = r#"定 整数列：列 为 【1，2，3】；
定 模式：典 为 {「类型」：「据」，「属性」：{「姓名」：{「类型」：「文」}，「年龄」：{「最小」：0}}}；
逐 项：典 于 【{「甲」：1}】 则
    言 项【「甲」】；
终
若 真 则
    言 1；
否则
    若 假 则
        言 2；
    终
终
"#;
        let v2 = migrate_v2(source);
        assert!(v2.migrated.contains("定 整数列：列<整> 为 【1，2，3】；"));
        assert!(v2.migrated.contains("定 模式：典<文，任意> 为"));
        assert!(v2.migrated.contains("逐 项：典<文，任意> 于"));
        assert!(v2.migrated.contains("否则若 假 则"));

        let compat = migrate_v2_with_options(source, MigrateOptions { compat_15: true });
        assert!(
            compat
                .migrated
                .contains("定 整数列：列<数> 为 【1，2，3】；")
        );
        assert!(compat.migrated.contains("定 模式：典<文，任意> 为"));
        assert!(compat.migrated.contains("逐 项：典<文，任意> 于"));
        assert!(!compat.migrated.contains("否则若"));
        assert!(compat.migrated.contains("否则\n    若 假 则"));
        assert!(!compat.items.iter().any(|i| i.rule == "YXM003"));
        // Idempotent in compat_15 mode too.
        let compat_second =
            migrate_v2_with_options(&compat.migrated, MigrateOptions { compat_15: true });
        assert!(!compat_second.changed);
        assert!(!compat_second.has_auto_fixes());
    }

    #[test]
    fn yxm006_renames_legacy_continue_flag_without_touching_v2_continue_stmt() {
        let legacy = r#"定 各项：列 为 【「甲」】；
令 继续：理 为 真；
当 继续 则
    置 继续 为 假；
终
"#;
        let plan = migrate_v2_with_options(legacy, MigrateOptions { compat_15: true });
        assert!(plan.changed);
        assert!(plan.items.iter().any(|i| i.rule == "YXM006"));
        assert!(plan.items.iter().any(|i| i.rule == "YXM002"));
        assert!(plan.migrated.contains("定 各项：列<文> 为 【「甲」】；"));
        assert!(plan.migrated.contains("令 继续标志：理 为 真；"));
        assert!(plan.migrated.contains("当 继续标志 则"));
        assert!(plan.migrated.contains("置 继续标志 为 假；"));

        let v2_native = r#"令 数：整 为 0；
当 数 < 3 则
    数 += 1；
    若 数 == 1 则
        继续；
    终
    若 数 == 2 则
        跳出；
    终
终
"#;
        let native_plan = migrate_v2(v2_native);
        assert!(!native_plan.changed);
        assert!(!native_plan.items.iter().any(|i| i.rule == "YXM006"));
    }

    #[test]
    fn yxm007_rewrites_typeof_number_comparisons_to_dual_compatible_is_number() {
        let legacy = r#"法 检（值：任意）：理 则
    若 类型（值） 等于 「数」 则
        归 真；
    终
    若 （类型（值） 不等于 「数」） 则
        归 假；
    终
    归 类型（值） 等于 「文」；
终
"#;
        let plan = migrate_v2_with_options(legacy, MigrateOptions { compat_15: true });
        assert!(plan.changed);
        assert_eq!(plan.items.iter().filter(|i| i.rule == "YXM007").count(), 2);
        assert!(
            plan.migrated.contains("若 （值 是 数） 则"),
            "{}",
            plan.migrated
        );
        assert!(
            plan.migrated.contains("若 （（非 （值 是 数））） 则"),
            "{}",
            plan.migrated
        );
        assert!(plan.migrated.contains("归 类型（值） 等于 「文」；"));
        let second = migrate_v2_with_options(&plan.migrated, MigrateOptions { compat_15: true });
        assert!(!second.changed);
    }
}
