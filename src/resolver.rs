use crate::ast::{
    Expr, ExprKind, InterpolationPart, LambdaBody, MatchArm, MatchArmBody, Stmt, StmtKind,
};
use crate::source::Span;
use std::collections::HashSet;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for SemanticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.span.render("语义有误", &self.message))
    }
}

impl std::error::Error for SemanticError {}

pub fn resolve(statements: &[Stmt]) -> Result<(), SemanticError> {
    Resolver {
        function_depth: 0,
        loop_depth: 0,
        class_depth: 0,
        class_has_superclass: Vec::new(),
    }
    .scope(statements, &[])
}

struct Resolver {
    function_depth: usize,
    loop_depth: usize,
    class_depth: usize,
    class_has_superclass: Vec<bool>,
}

impl Resolver {
    fn scope(&mut self, statements: &[Stmt], initial: &[String]) -> Result<(), SemanticError> {
        let mut names: HashSet<String> = initial.iter().cloned().collect();
        for statement in statements {
            for (name, span) in declared_names(statement) {
                if !names.insert(name.to_owned()) {
                    return Err(self.error(format!("同一作用域重复声明“{name}”"), span.clone()));
                }
            }
            self.statement(statement)?;
        }
        Ok(())
    }

    fn resolve_match_arms(&mut self, arms: &[MatchArm]) -> Result<(), SemanticError> {
        for arm in arms {
            if let Some(guard) = &arm.guard {
                self.expression(guard)?;
            }
            let bound: Vec<String> = arm
                .pattern
                .bound_names()
                .into_iter()
                .map(|(n, _)| n.to_owned())
                .collect();
            match &arm.body {
                MatchArmBody::Expr(expr) => self.expression(expr)?,
                MatchArmBody::Stmt(stmt) => {
                    self.scope(std::slice::from_ref(stmt.as_ref()), &bound)?
                }
                MatchArmBody::Block(stmts) => self.scope(stmts, &bound)?,
            }
        }
        Ok(())
    }

    fn statement(&mut self, statement: &Stmt) -> Result<(), SemanticError> {
        match &statement.kind {
            StmtKind::Let { value, .. }
            | StmtKind::Destructure { value, .. }
            | StmtKind::Throw(value)
            | StmtKind::Print(value) => self.expression(value),
            StmtKind::Set { target, value } | StmtKind::CompoundSet { target, value, .. } => {
                self.expression(target)?;
                self.expression(value)
            }
            StmtKind::Expression(expression) => self.expression(expression),
            StmtKind::If {
                condition,
                then_branch,
                else_if_branches,
                else_branch,
            } => {
                self.expression(condition)?;
                self.scope(then_branch, &[])?;
                for (elif_condition, elif_body) in else_if_branches {
                    self.expression(elif_condition)?;
                    self.scope(elif_body, &[])?;
                }
                self.scope(else_branch, &[])
            }
            StmtKind::Match { subject, arms } => {
                self.expression(subject)?;
                self.resolve_match_arms(arms)
            }
            StmtKind::While { condition, body } => {
                self.expression(condition)?;
                self.loop_depth += 1;
                let result = self.scope(body, &[]);
                self.loop_depth -= 1;
                result
            }
            StmtKind::For {
                name,
                iterable,
                body,
                ..
            } => {
                self.expression(iterable)?;
                self.loop_depth += 1;
                let result = self.scope(body, std::slice::from_ref(name));
                self.loop_depth -= 1;
                result
            }
            StmtKind::Break => {
                if self.loop_depth == 0 {
                    return Err(self.error("“跳出”只能用于循环体内部", statement.span.clone()));
                }
                Ok(())
            }
            StmtKind::Continue => {
                if self.loop_depth == 0 {
                    return Err(self.error("“继续”只能用于循环体内部", statement.span.clone()));
                }
                Ok(())
            }
            StmtKind::Function {
                params, body, name, ..
            } => {
                let mut names = HashSet::new();
                for parameter in params {
                    if !names.insert(parameter.name.clone()) {
                        return Err(self.error(
                            format!("法“{name}”重复使用参数“{}”", parameter.name),
                            parameter.span.clone(),
                        ));
                    }
                    if let Some(default) = &parameter.default {
                        self.expression(default)?;
                    }
                }
                let params: Vec<String> = params.iter().map(|param| param.name.clone()).collect();
                let saved_loop_depth = self.loop_depth;
                self.loop_depth = 0;
                self.function_depth += 1;
                let result = self.scope(body, &params);
                self.function_depth -= 1;
                self.loop_depth = saved_loop_depth;
                result
            }
            StmtKind::Class {
                name,
                superclass,
                fields,
                methods,
                ..
            } => {
                if superclass
                    .as_ref()
                    .is_some_and(|superclass| superclass.is_single(name))
                {
                    return Err(self.error("类不可承自身", statement.span.clone()));
                }
                let mut member_names = HashSet::new();
                for field in fields {
                    if !member_names.insert(&field.name) {
                        return Err(self.error(
                            format!("类“{name}”重复声明成员“{}”", field.name),
                            field.span.clone(),
                        ));
                    }
                    if let Some(initial) = &field.initial {
                        self.expression(initial)?;
                    }
                }
                for method in methods {
                    let StmtKind::Function {
                        name: method_name, ..
                    } = &method.kind
                    else {
                        continue;
                    };
                    if !member_names.insert(method_name) {
                        return Err(self.error(
                            format!("类“{name}”重复声明成员“{method_name}”"),
                            method.span.clone(),
                        ));
                    }
                }
                self.class_depth += 1;
                self.class_has_superclass.push(superclass.is_some());
                let result = methods.iter().try_for_each(|method| self.statement(method));
                self.class_has_superclass.pop();
                self.class_depth -= 1;
                result
            }
            StmtKind::Enum {
                name,
                variants,
                methods,
                ..
            } => {
                let mut member_names = HashSet::new();
                for variant in variants {
                    if !member_names.insert(&variant.name) {
                        return Err(self.error(
                            format!("枚“{name}”重复声明成员“{}”", variant.name),
                            variant.span.clone(),
                        ));
                    }
                }
                for method in methods {
                    let StmtKind::Function {
                        name: method_name, ..
                    } = &method.kind
                    else {
                        continue;
                    };
                    if !member_names.insert(method_name) {
                        return Err(self.error(
                            format!("枚“{name}”重复声明成员“{method_name}”"),
                            method.span.clone(),
                        ));
                    }
                }
                self.class_depth += 1;
                self.class_has_superclass.push(false);
                let result = methods.iter().try_for_each(|method| self.statement(method));
                self.class_has_superclass.pop();
                self.class_depth -= 1;
                result
            }
            StmtKind::Protocol {
                name,
                fields,
                methods,
                ..
            } => {
                let mut members = HashSet::new();
                for field in fields {
                    if field.initial.is_some() {
                        return Err(self.error("协之域不可有初值", field.span.clone()));
                    }
                    if !members.insert(&field.name) {
                        return Err(self.error(
                            format!("协“{name}”重复声明成员“{}”", field.name),
                            field.span.clone(),
                        ));
                    }
                }
                for method in methods {
                    let StmtKind::Function {
                        name: method_name, ..
                    } = &method.kind
                    else {
                        continue;
                    };
                    if !members.insert(method_name) {
                        return Err(self.error(
                            format!("协“{name}”重复声明成员“{method_name}”"),
                            method.span.clone(),
                        ));
                    }
                    self.statement(method)?;
                }
                Ok(())
            }
            StmtKind::Import { .. } | StmtKind::ImportMembers { .. } => Ok(()),
            StmtKind::Try {
                try_branch,
                error_name,
                catch_branch,
                finally_branch,
            } => {
                self.scope(try_branch, &[])?;
                if let Some(error_name) = error_name {
                    self.scope(catch_branch, std::slice::from_ref(error_name))?;
                }
                if let Some(finally_branch) = finally_branch {
                    self.scope(finally_branch, &[])?;
                }
                Ok(())
            }
            StmtKind::Return(expression) => {
                if self.function_depth == 0 {
                    return Err(self.error("“归”只能用于法之内", statement.span.clone()));
                }
                if let Some(expression) = expression {
                    self.expression(expression)?;
                }
                Ok(())
            }
        }
    }

    fn expression(&mut self, expression: &Expr) -> Result<(), SemanticError> {
        match &expression.kind {
            ExprKind::Literal(_) | ExprKind::Variable(_) => Ok(()),
            ExprKind::StringInterpolation(parts) => {
                for part in parts {
                    if let InterpolationPart::Expr(expr) = part {
                        self.expression(expr)?;
                    }
                }
                Ok(())
            }
            ExprKind::Lambda { params, body, .. } => {
                let mut names = HashSet::new();
                for parameter in params {
                    if !names.insert(parameter.name.clone()) {
                        return Err(self.error(
                            format!("匿名法重复使用参数“{}”", parameter.name),
                            parameter.span.clone(),
                        ));
                    }
                    if let Some(default) = &parameter.default {
                        self.expression(default)?;
                    }
                }
                let param_names: Vec<String> =
                    params.iter().map(|param| param.name.clone()).collect();
                let saved_loop_depth = self.loop_depth;
                self.loop_depth = 0;
                self.function_depth += 1;
                let result = match body {
                    LambdaBody::Expr(expr) => self.expression(expr),
                    LambdaBody::Block(stmts) => self.scope(stmts, &param_names),
                };
                self.function_depth -= 1;
                self.loop_depth = saved_loop_depth;
                result
            }
            ExprKind::Match { subject, arms } => {
                self.expression(subject)?;
                self.resolve_match_arms(arms)
            }
            ExprKind::This => {
                if self.class_depth == 0 {
                    Err(self.error("“此”只能用于类之法内或枚举方法内", expression.span.clone()))
                } else {
                    Ok(())
                }
            }
            ExprKind::Super { .. } => {
                if self.class_depth == 0 {
                    Err(self.error("“父”只能用于类之法内", expression.span.clone()))
                } else if !self.class_has_superclass.last().copied().unwrap_or(false) {
                    Err(self.error("无父类之类不可使用“父”", expression.span.clone()))
                } else {
                    Ok(())
                }
            }
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                items.iter().try_for_each(|item| self.expression(item))
            }
            ExprKind::Map(entries) => entries.iter().try_for_each(|(key, value)| {
                self.expression(key)?;
                self.expression(value)
            }),
            ExprKind::Unary { right, .. } => self.expression(right),
            ExprKind::Await { task } => self.expression(task),
            ExprKind::Binary { left, right, .. } => {
                self.expression(left)?;
                self.expression(right)
            }
            ExprKind::TypeTest { value, .. } => self.expression(value),
            ExprKind::TypeApply { target, .. } => self.expression(target),
            ExprKind::Call { callee, arguments } => {
                self.expression(callee)?;
                arguments
                    .iter()
                    .try_for_each(|argument| self.expression(argument))
            }
            ExprKind::Get { object, .. } => self.expression(object),
            ExprKind::Index { object, index } => {
                self.expression(object)?;
                self.expression(index)
            }
            ExprKind::Slice { object, start, end } => {
                self.expression(object)?;
                if let Some(start) = start {
                    self.expression(start)?;
                }
                if let Some(end) = end {
                    self.expression(end)?;
                }
                Ok(())
            }
        }
    }

    fn error(&self, message: impl Into<String>, span: Span) -> SemanticError {
        SemanticError {
            message: message.into(),
            span,
        }
    }
}

fn declared_names(statement: &Stmt) -> Vec<(String, Span)> {
    match &statement.kind {
        StmtKind::Let { name, .. }
        | StmtKind::Function { name, .. }
        | StmtKind::Class { name, .. }
        | StmtKind::Enum { name, .. }
        | StmtKind::Protocol { name, .. } => vec![(name.clone(), statement.span.clone())],
        StmtKind::Destructure { pattern, .. } => pattern
            .bound_names()
            .into_iter()
            .map(|(name, span)| (name.to_owned(), span.clone()))
            .collect(),
        StmtKind::Import { alias, .. } => vec![(alias.clone(), statement.span.clone())],
        StmtKind::ImportMembers { members, .. } => members
            .iter()
            .map(|member| (member.alias.clone(), member.span.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer, parser};

    fn statements(source: &str) -> Vec<Stmt> {
        parser::parse(lexer::scan(source).unwrap()).unwrap()
    }

    #[test]
    fn rejects_return_outside_function_with_source() {
        let error = resolve(&statements("归 1；")).unwrap_err();
        assert!(error.message.contains("法之内"));
        assert!(error.to_string().contains("归 1；"));
    }

    #[test]
    fn rejects_this_outside_class() {
        let error = resolve(&statements("言 此.姓名；")).unwrap_err();
        assert!(error.message.contains("类之法内"));
    }

    #[test]
    fn permits_this_in_nested_method_function() {
        let source = "类 人 则 法 取（）则 法 内（）则 归 此.姓名；终 归 内；终 终";
        resolve(&statements(source)).unwrap();
    }

    #[test]
    fn rejects_conflicting_public_module_reexports() {
        let source = "公 引「views.yx」为 组件；公 引「controls.yx」为 组件；";
        let error = resolve(&statements(source)).unwrap_err();
        assert_eq!(error.message, "同一作用域重复声明“组件”");
    }
}
