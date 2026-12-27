//! 非破坏性默认静态 Lint（仅产出警告，不影响既有代码编译与退出码）。

use crate::ast::{
    Expr, ExprKind, InterpolationPart, LambdaBody, MatchArm, MatchArmBody, Stmt, StmtKind,
};
use crate::source::Span;
use std::collections::{HashMap, HashSet};

pub const CODE_UNUSED_LOCAL: &str = "YXW001";
pub const CODE_UNNECESSARY_MUT: &str = "YXW002";
pub const CODE_UNREACHABLE_STATEMENT: &str = "YXW003";
pub const CODE_DUPLICATE_IMPORT: &str = "YXW004";
pub const CODE_CONSTANT_CONDITION: &str = "YXW005";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintWarning {
    pub code: &'static str,
    pub message: String,
    pub hint: String,
    pub span: Span,
}

pub fn analyze(statements: &[Stmt]) -> Vec<LintWarning> {
    let mut analyzer = LintAnalyzer::default();
    analyzer.check_duplicate_imports(statements);
    analyzer.visit_block(statements, false);
    analyzer.warnings.sort_by(|left, right| {
        (left.span.line, left.span.column, left.code).cmp(&(
            right.span.line,
            right.span.column,
            right.code,
        ))
    });
    analyzer.warnings
}

#[derive(Debug)]
struct LocalBinding {
    name: String,
    mutable: bool,
    span: Span,
    used: bool,
    mutated: bool,
}

#[derive(Debug, Clone, Copy)]
enum ScopeSlot {
    Local(usize),
    Shadowed,
}

#[derive(Default)]
struct LintAnalyzer {
    warnings: Vec<LintWarning>,
    scopes: Vec<HashMap<String, ScopeSlot>>,
    bindings: Vec<LocalBinding>,
}

impl LintAnalyzer {
    fn visit_match_arms(&mut self, arms: &[MatchArm], in_function: bool) {
        for arm in arms {
            let mut arm_scope = HashMap::new();
            for (name, _) in arm.pattern.bound_names() {
                arm_scope.insert(name.to_owned(), ScopeSlot::Shadowed);
            }
            self.scopes.push(arm_scope);
            if let Some(guard) = &arm.guard {
                self.visit_expr(guard);
            }
            match &arm.body {
                MatchArmBody::Expr(expr) => self.visit_expr(expr),
                MatchArmBody::Stmt(stmt) => self.visit_statement(stmt, in_function),
                MatchArmBody::Block(stmts) => self.visit_block(stmts, in_function),
            }
            self.scopes.pop();
        }
    }

    fn check_duplicate_imports(&mut self, statements: &[Stmt]) {
        let mut seen = HashSet::new();
        for statement in statements {
            let import_key = match &statement.kind {
                StmtKind::Import { path, .. } => Some((path, false)),
                StmtKind::ImportMembers { path, .. } => Some((path, true)),
                _ => None,
            };
            if let Some((path, is_members)) = import_key
                && !seen.insert((path.clone(), statement.public, is_members))
            {
                self.warnings.push(LintWarning {
                    code: CODE_DUPLICATE_IMPORT,
                    message: format!("重复导入模块“{path}”"),
                    hint: "请合并为单一导入语句或复用既有别名".into(),
                    span: statement.span.clone(),
                });
            }
        }
    }

    fn visit_block(&mut self, statements: &[Stmt], in_function: bool) {
        self.scopes.push(HashMap::new());
        let mut terminated = false;
        for statement in statements {
            if terminated {
                self.warnings.push(LintWarning {
                    code: CODE_UNREACHABLE_STATEMENT,
                    message: "“归”或“抛”之后的语句不可达".into(),
                    hint: "请移除不可达语句或调整控制流".into(),
                    span: statement.span.clone(),
                });
                break;
            }
            self.visit_statement(statement, in_function);
            if matches!(
                statement.kind,
                StmtKind::Return(_) | StmtKind::Throw(_) | StmtKind::Break | StmtKind::Continue
            ) {
                terminated = true;
            }
        }
        self.scopes.pop();
    }

    fn visit_statement(&mut self, statement: &Stmt, in_function: bool) {
        match &statement.kind {
            StmtKind::Let {
                name,
                value,
                mutable,
                ..
            } => {
                self.visit_expr(value);
                if in_function {
                    let id = self.bindings.len();
                    self.bindings.push(LocalBinding {
                        name: name.clone(),
                        mutable: *mutable,
                        span: statement.span.clone(),
                        used: false,
                        mutated: false,
                    });
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(name.clone(), ScopeSlot::Local(id));
                    }
                } else if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name.clone(), ScopeSlot::Shadowed);
                }
            }
            StmtKind::Destructure {
                pattern,
                value,
                mutable,
            } => {
                self.visit_expr(value);
                for (name, span) in pattern.bound_names() {
                    if in_function {
                        let id = self.bindings.len();
                        self.bindings.push(LocalBinding {
                            name: name.to_owned(),
                            mutable: *mutable,
                            span: span.clone(),
                            used: false,
                            mutated: false,
                        });
                        if let Some(scope) = self.scopes.last_mut() {
                            scope.insert(name.to_owned(), ScopeSlot::Local(id));
                        }
                    } else if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(name.to_owned(), ScopeSlot::Shadowed);
                    }
                }
            }
            StmtKind::Set { target, value } => {
                self.visit_expr(value);
                match &target.kind {
                    ExprKind::Variable(name) => self.mark_mutated(name),
                    ExprKind::Get { object, .. } => {
                        self.mark_root_mutated(object);
                        self.visit_expr(object);
                    }
                    ExprKind::Index { object, index } => {
                        self.mark_root_mutated(object);
                        self.visit_expr(object);
                        self.visit_expr(index);
                    }
                    _ => self.visit_expr(target),
                }
            }
            StmtKind::CompoundSet { target, value, .. } => {
                self.visit_expr(value);
                match &target.kind {
                    ExprKind::Variable(name) => {
                        self.mark_used(name);
                        self.mark_mutated(name);
                    }
                    ExprKind::Get { object, .. } => {
                        self.mark_root_mutated(object);
                        self.visit_expr(object);
                    }
                    ExprKind::Index { object, index } => {
                        self.mark_root_mutated(object);
                        self.visit_expr(object);
                        self.visit_expr(index);
                    }
                    _ => self.visit_expr(target),
                }
            }
            StmtKind::Print(expr) | StmtKind::Expression(expr) | StmtKind::Throw(expr) => {
                self.visit_expr(expr);
            }
            StmtKind::Return(Some(expr)) => self.visit_expr(expr),
            StmtKind::Return(None)
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Import { .. }
            | StmtKind::ImportMembers { .. } => {}
            StmtKind::If {
                condition,
                then_branch,
                else_if_branches,
                else_branch,
            } => {
                if let ExprKind::Literal(crate::ast::Literal::Bool(value)) = &condition.kind {
                    let label = if *value { "恒真" } else { "恒假" };
                    self.warnings.push(LintWarning {
                        code: CODE_CONSTANT_CONDITION,
                        message: format!("“若”条件为{label}字面量"),
                        hint: "请简化冗余条件分支或改用动态表达式".into(),
                        span: condition.span.clone(),
                    });
                }
                self.visit_expr(condition);
                self.visit_block(then_branch, in_function);
                for (elif_condition, elif_body) in else_if_branches {
                    if let ExprKind::Literal(crate::ast::Literal::Bool(value)) =
                        &elif_condition.kind
                    {
                        let label = if *value { "恒真" } else { "恒假" };
                        self.warnings.push(LintWarning {
                            code: CODE_CONSTANT_CONDITION,
                            message: format!("“否则若”条件为{label}字面量"),
                            hint: "请简化冗余条件分支或改用动态表达式".into(),
                            span: elif_condition.span.clone(),
                        });
                    }
                    self.visit_expr(elif_condition);
                    self.visit_block(elif_body, in_function);
                }
                if !else_branch.is_empty() {
                    self.visit_block(else_branch, in_function);
                }
            }
            StmtKind::Match { subject, arms } => {
                self.visit_expr(subject);
                self.visit_match_arms(arms, in_function);
            }
            StmtKind::While { condition, body } => {
                self.visit_expr(condition);
                self.visit_block(body, in_function);
            }
            StmtKind::For {
                name,
                iterable,
                body,
                ..
            } => {
                self.visit_expr(iterable);
                self.scopes
                    .push(HashMap::from([(name.clone(), ScopeSlot::Shadowed)]));
                self.visit_block(body, in_function);
                self.scopes.pop();
            }
            StmtKind::Function {
                name, params, body, ..
            } => {
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name.clone(), ScopeSlot::Shadowed);
                }
                let start_bindings = self.bindings.len();
                self.scopes.push(HashMap::new());
                for param in params {
                    if let Some(default) = &param.default {
                        self.visit_expr(default);
                    }
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(param.name.clone(), ScopeSlot::Shadowed);
                    }
                }
                self.visit_block(body, true);
                self.scopes.pop();
                self.emit_function_binding_warnings(start_bindings);
            }
            StmtKind::Class {
                fields, methods, ..
            } => {
                for field in fields {
                    if let Some(initial) = &field.initial {
                        self.visit_expr(initial);
                    }
                }
                for method in methods {
                    self.visit_statement(method, false);
                }
            }
            StmtKind::Enum { methods, .. } => {
                for method in methods {
                    self.visit_statement(method, false);
                }
            }
            StmtKind::Protocol { fields, .. } => {
                for field in fields {
                    if let Some(initial) = &field.initial {
                        self.visit_expr(initial);
                    }
                }
            }
            StmtKind::Try {
                try_branch,
                error_name,
                catch_branch,
                finally_branch,
            } => {
                self.visit_block(try_branch, in_function);
                if let Some(error_name) = error_name {
                    self.scopes
                        .push(HashMap::from([(error_name.clone(), ScopeSlot::Shadowed)]));
                    self.visit_block(catch_branch, in_function);
                    self.scopes.pop();
                }
                if let Some(finally_branch) = finally_branch {
                    self.visit_block(finally_branch, in_function);
                }
            }
        }
    }

    fn emit_function_binding_warnings(&mut self, start_index: usize) {
        let locals = self.bindings.drain(start_index..).collect::<Vec<_>>();
        for binding in locals {
            if is_intentionally_unused(&binding.name) {
                continue;
            }
            if !binding.used && !binding.mutated {
                self.warnings.push(LintWarning {
                    code: CODE_UNUSED_LOCAL,
                    message: format!("局部变量“{}”声明后未使用", binding.name),
                    hint: "若有意忽略，可将名称前缀改为“_”或移除该声明".into(),
                    span: binding.span,
                });
            } else if binding.mutable && !binding.mutated {
                self.warnings.push(LintWarning {
                    code: CODE_UNNECESSARY_MUT,
                    message: format!("可变变量“{}”在作用域内未被改写", binding.name),
                    hint: "建议将“令”改为“定”以明确不可变意图".into(),
                    span: binding.span,
                });
            }
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Literal(_) | ExprKind::This | ExprKind::Super { .. } => {}
            ExprKind::StringInterpolation(parts) => {
                for part in parts {
                    if let InterpolationPart::Expr(inner) = part {
                        self.visit_expr(inner);
                    }
                }
            }
            ExprKind::Lambda { params, body, .. } => {
                let start_bindings = self.bindings.len();
                self.scopes.push(HashMap::new());
                for param in params {
                    if let Some(default) = &param.default {
                        self.visit_expr(default);
                    }
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(param.name.clone(), ScopeSlot::Shadowed);
                    }
                }
                match body {
                    LambdaBody::Expr(inner) => self.visit_expr(inner),
                    LambdaBody::Block(stmts) => self.visit_block(stmts, true),
                }
                self.scopes.pop();
                self.emit_function_binding_warnings(start_bindings);
            }
            ExprKind::Match { subject, arms } => {
                self.visit_expr(subject);
                self.visit_match_arms(arms, true);
            }
            ExprKind::Variable(name) => self.mark_used(name),
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                for item in items {
                    self.visit_expr(item);
                }
            }
            ExprKind::Map(entries) => {
                for (key, value) in entries {
                    self.visit_expr(key);
                    self.visit_expr(value);
                }
            }
            ExprKind::Unary { right, .. } => self.visit_expr(right),
            ExprKind::Binary { left, right, .. } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            ExprKind::TypeTest { value, .. } => self.visit_expr(value),
            ExprKind::TypeApply { target, .. } => self.visit_expr(target),
            ExprKind::Call { callee, arguments } => {
                if let ExprKind::Variable(name) = &callee.kind
                    && matches!(name.as_str(), "追加" | "插入" | "弹出" | "删除")
                    && let Some(first) = arguments.first()
                {
                    self.mark_root_mutated(first);
                }
                self.visit_expr(callee);
                for argument in arguments {
                    self.visit_expr(argument);
                }
            }
            ExprKind::Get { object, .. } => self.visit_expr(object),
            ExprKind::Index { object, index } => {
                self.visit_expr(object);
                self.visit_expr(index);
            }
            ExprKind::Slice { object, start, end } => {
                self.visit_expr(object);
                if let Some(start) = start {
                    self.visit_expr(start);
                }
                if let Some(end) = end {
                    self.visit_expr(end);
                }
            }
            ExprKind::Await { task } => self.visit_expr(task),
        }
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        for scope in self.scopes.iter().rev() {
            if let Some(slot) = scope.get(name) {
                return match slot {
                    ScopeSlot::Local(id) => Some(*id),
                    ScopeSlot::Shadowed => None,
                };
            }
        }
        None
    }

    fn mark_used(&mut self, name: &str) {
        if let Some(id) = self.lookup(name)
            && let Some(binding) = self.bindings.get_mut(id)
        {
            binding.used = true;
        }
    }

    fn mark_mutated(&mut self, name: &str) {
        if let Some(id) = self.lookup(name)
            && let Some(binding) = self.bindings.get_mut(id)
        {
            binding.mutated = true;
        }
    }

    fn mark_root_mutated(&mut self, expr: &Expr) {
        let mut current = expr;
        loop {
            match &current.kind {
                ExprKind::Variable(name) => {
                    self.mark_mutated(name);
                    break;
                }
                ExprKind::Get { object, .. } | ExprKind::Index { object, .. } => {
                    current = object;
                }
                _ => break,
            }
        }
    }
}

fn is_intentionally_unused(name: &str) -> bool {
    name.starts_with('_') || name.starts_with("未使用")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_unused_local_unnecessary_mut_unreachable_and_duplicate_import() {
        let source = r#"
            引「标准:数学」为 数学一；
            引「标准:数学」为 数学二；
            法 示例（参数：数）：数 则
                定 未用 为 1；
                定 _忽略 为 2；
                令 不变 为 参数 加 1；
                令 会变 为 0；
                若 真 则
                    置 会变 为 不变 加 1；
                终
                归 会变；
                言 999；
            终
        "#;
        let statements = crate::parse(source).unwrap();
        let warnings = analyze(&statements);
        let codes = warnings
            .iter()
            .map(|warning| warning.code)
            .collect::<Vec<_>>();
        assert!(codes.contains(&CODE_DUPLICATE_IMPORT), "{warnings:?}");
        assert!(codes.contains(&CODE_UNUSED_LOCAL), "{warnings:?}");
        assert!(codes.contains(&CODE_UNNECESSARY_MUT), "{warnings:?}");
        assert!(codes.contains(&CODE_UNREACHABLE_STATEMENT), "{warnings:?}");
        assert!(codes.contains(&CODE_CONSTANT_CONDITION), "{warnings:?}");
        assert!(
            !warnings
                .iter()
                .any(|warning| warning.message.contains("_忽略")),
            "{warnings:?}"
        );
    }

    #[test]
    fn treats_mutating_collection_builtins_and_closures_without_false_positives() {
        let source = r#"
            法 示例（）：数 则
                令 列表：列<数> 为【1】；
                追加（列表，2）；
                令 计数 为 0；
                法 递增（） 则
                    置 计数 为 计数 加 1；
                终
                递增（）；
                归 长度（列表）加 计数；
            终
        "#;
        let statements = crate::parse(source).unwrap();
        let warnings = analyze(&statements);
        assert!(warnings.is_empty(), "不应产生误报：{warnings:?}");
    }
}
