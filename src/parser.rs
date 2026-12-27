use crate::ast::{
    EnumVariantDecl, EnumVariantField, Expr, ExprKind, FieldDecl, InterpolationPart, LambdaBody,
    Literal, MatchArm, MatchArmBody, Parameter, Pattern, PatternKind, Stmt, StmtKind, TypeKind,
    TypeParam, TypePath, TypePathSegment, TypeRef, Visibility,
};
use crate::source::Span;
use crate::token::{InterpTokenPart, Token, TokenKind};
use std::collections::{BTreeSet, HashSet};
use std::fmt;

const MAX_SYNTAX_DEPTH: usize = 32;
const MAX_CHAIN_DEPTH: usize = 128;
const SYNTAX_DEPTH_ERROR: &str = "语法结构深度不得超过 32 层";
const CHAIN_DEPTH_ERROR: &str = "链式表达式长度不得超过 128 层";

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub line: usize,
    pub column: usize,
    pub span: Span,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.span.render("语法有误", &self.message))
    }
}

impl std::error::Error for ParseError {}

pub fn parse(tokens: Vec<Token>) -> Result<Vec<Stmt>, ParseError> {
    Parser {
        tokens,
        current: 0,
        scope_depth: 0,
        statement_depth: 0,
        expression_depth: 0,
        type_depth: 0,
    }
    .program()
}

/// 带错误恢复的解析入口：遇到语法错误时记录诊断并同步到下一个语句/声明边界，
/// 返回已经成功解析的部分 AST 与全部语法错误（供 LSP 等编辑器工具使用）。
pub fn parse_recovering(tokens: Vec<Token>) -> (Vec<Stmt>, Vec<ParseError>) {
    Parser {
        tokens,
        current: 0,
        scope_depth: 0,
        statement_depth: 0,
        expression_depth: 0,
        type_depth: 0,
    }
    .program_recovering()
}

struct ParsedExpr {
    expr: Expr,
    depth: usize,
}

struct Parser {
    tokens: Vec<Token>,
    current: usize,
    scope_depth: usize,
    statement_depth: usize,
    expression_depth: usize,
    type_depth: usize,
}

impl Parser {
    fn program(&mut self) -> Result<Vec<Stmt>, ParseError> {
        let mut statements = Vec::new();
        while !self.check(&TokenKind::Eof) {
            statements.push(self.declaration()?);
        }
        Ok(statements)
    }

    fn program_recovering(&mut self) -> (Vec<Stmt>, Vec<ParseError>) {
        const MAX_RECOVERED_ERRORS: usize = 64;
        let mut statements = Vec::new();
        let mut errors = Vec::new();
        while !self.check(&TokenKind::Eof) {
            let start_pos = self.current;
            self.scope_depth = 0;
            self.statement_depth = 0;
            self.expression_depth = 0;
            self.type_depth = 0;
            match self.declaration() {
                Ok(statement) => statements.push(statement),
                Err(error) => {
                    errors.push(error);
                    if errors.len() >= MAX_RECOVERED_ERRORS {
                        break;
                    }
                    self.synchronize(start_pos);
                }
            }
        }
        (statements, errors)
    }

    fn synchronize(&mut self, start_pos: usize) {
        if self.current == start_pos && !self.check(&TokenKind::Eof) {
            self.advance();
        }
        while !self.check(&TokenKind::Eof) {
            if matches!(self.previous().kind, TokenKind::Semicolon | TokenKind::End) {
                return;
            }
            if matches!(
                self.peek().kind,
                TokenKind::Public
                    | TokenKind::Let
                    | TokenKind::Const
                    | TokenKind::Set
                    | TokenKind::Function
                    | TokenKind::Async
                    | TokenKind::Class
                    | TokenKind::Enum
                    | TokenKind::Protocol
                    | TokenKind::Import
                    | TokenKind::If
                    | TokenKind::Match
                    | TokenKind::While
                    | TokenKind::For
                    | TokenKind::Break
                    | TokenKind::Continue
                    | TokenKind::Try
                    | TokenKind::Return
                    | TokenKind::Print
                    | TokenKind::Throw
            ) {
                return;
            }
            self.advance();
        }
    }

    fn declaration(&mut self) -> Result<Stmt, ParseError> {
        self.with_statement_depth(Self::declaration_inner)
    }

    fn declaration_inner(&mut self) -> Result<Stmt, ParseError> {
        if self.matches(&TokenKind::Public) {
            let public_span = self.previous().span.clone();
            let mut statement = self.declaration()?;
            if !matches!(
                statement.kind,
                StmtKind::Let { .. }
                    | StmtKind::Destructure { .. }
                    | StmtKind::Function { .. }
                    | StmtKind::Class { .. }
                    | StmtKind::Enum { .. }
                    | StmtKind::Protocol { .. }
                    | StmtKind::Import { .. }
                    | StmtKind::ImportMembers { .. }
            ) {
                return Err(ParseError {
                    message: "“公”只可修饰变量、常量、法、类、枚、协或顶层引入".into(),
                    line: public_span.line,
                    column: public_span.column,
                    span: public_span,
                });
            }
            if matches!(
                statement.kind,
                StmtKind::Import { .. } | StmtKind::ImportMembers { .. }
            ) && self.scope_depth > 0
            {
                return Err(ParseError {
                    message: "“公 引”只可用于模块顶层".into(),
                    line: public_span.line,
                    column: public_span.column,
                    span: public_span,
                });
            }
            statement.public = true;
            return Ok(statement);
        }
        if self.matches(&TokenKind::Let) {
            return self.let_statement(self.previous().span.clone(), true);
        }
        if self.matches(&TokenKind::Const) {
            return self.let_statement(self.previous().span.clone(), false);
        }
        if self.check(&TokenKind::Function)
            && !matches!(self.peek_offset_kind(1), Some(TokenKind::LeftParen))
        {
            let start = self.advance().span.clone();
            return self.function_statement(start, false);
        }
        if self.check(&TokenKind::Async)
            && !(matches!(self.peek_offset_kind(1), Some(TokenKind::Function))
                && matches!(self.peek_offset_kind(2), Some(TokenKind::LeftParen)))
        {
            let start = self.advance().span.clone();
            self.consume(&TokenKind::Function, "“异”之后须有“法”")?;
            return self.function_statement(start, true);
        }
        if self.matches(&TokenKind::Class) {
            return self.class_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Enum) {
            return self.enum_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Protocol) {
            return self.protocol_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Import) {
            return self.import_statement(self.previous().span.clone());
        }
        self.statement()
    }

    fn let_statement(&mut self, start: Span, mutable: bool) -> Result<Stmt, ParseError> {
        if self.check(&TokenKind::LeftParen) || self.check(&TokenKind::LeftBracket) {
            let pattern = self.binding_pattern(0)?;
            let mut seen = HashSet::new();
            for (name, span) in pattern.bound_names() {
                if !seen.insert(name) {
                    return Err(ParseError {
                        message: format!("解构模式中变量名“{name}”重复"),
                        line: span.line,
                        column: span.column,
                        span: span.clone(),
                    });
                }
            }
            self.consume(&TokenKind::Be, "解构模式之后须有“为”")?;
            let value = self.expression()?;
            self.end_statement()?;
            return Ok(self.stmt(
                start,
                StmtKind::Destructure {
                    pattern,
                    value,
                    mutable,
                },
            ));
        }
        let (name, _) = self.identifier_token(if mutable {
            "“令”之后须有变量名"
        } else {
            "“定”之后须有常量名"
        })?;
        let type_ref = self.optional_type_ref()?;
        self.consume(&TokenKind::Be, "变量名之后须有“为”")?;
        let value = self.expression()?;
        self.end_statement()?;
        Ok(self.stmt(
            start,
            StmtKind::Let {
                name,
                type_ref,
                value,
                mutable,
            },
        ))
    }

    fn binding_pattern(&mut self, depth: usize) -> Result<Pattern, ParseError> {
        if depth >= MAX_SYNTAX_DEPTH {
            return Err(self.error_here(SYNTAX_DEPTH_ERROR));
        }
        if self.matches(&TokenKind::LeftParen) {
            let open = self.previous().span.clone();
            if self.check(&TokenKind::RightParen) {
                return Err(self.error_here("解构元组至少须有一项"));
            }
            let first = self.binding_pattern(depth + 1)?;
            if !self.matches(&TokenKind::Comma) {
                return Err(
                    self.error_here("解构元组须以逗号分隔多项，单元素元组请写为“（名称，）”")
                );
            }
            let mut items = vec![first];
            while !self.check(&TokenKind::RightParen) {
                items.push(self.binding_pattern(depth + 1)?);
                if !self.matches(&TokenKind::Comma) {
                    break;
                }
            }
            let close = self
                .consume(&TokenKind::RightParen, "解构元组末尾须有右括号")?
                .span
                .clone();
            return Ok(Pattern::new(
                PatternKind::Tuple(items),
                open.through(&close),
            ));
        }
        if self.matches(&TokenKind::LeftBracket) {
            let open = self.previous().span.clone();
            let mut prefix = Vec::new();
            let mut rest: Option<Box<Pattern>> = None;
            let mut suffix = Vec::new();
            if !self.check(&TokenKind::RightBracket) {
                loop {
                    if self.matches(&TokenKind::DotDotDot) {
                        let dots_span = self.previous().span.clone();
                        if rest.is_some() {
                            return Err(ParseError {
                                message: "列表解构模式至多只能有一个“...”剩余绑定".into(),
                                line: dots_span.line,
                                column: dots_span.column,
                                span: dots_span,
                            });
                        }
                        let (name, name_span) =
                            self.identifier_token("“...”之后须有剩余绑定名或“_”")?;
                        if name == "_" {
                            rest = Some(Box::new(Pattern::new(
                                PatternKind::Wildcard,
                                dots_span.through(&name_span),
                            )));
                        } else {
                            let type_ref = self.optional_type_ref()?;
                            let end_span = type_ref
                                .as_ref()
                                .map_or_else(|| name_span.clone(), |ty| ty.span.clone());
                            rest = Some(Box::new(Pattern::new(
                                PatternKind::Identifier { name, type_ref },
                                dots_span.through(&end_span),
                            )));
                        }
                    } else {
                        let item = self.binding_pattern(depth + 1)?;
                        if rest.is_some() {
                            suffix.push(item);
                        } else {
                            prefix.push(item);
                        }
                    }
                    if !self.matches(&TokenKind::Comma) {
                        break;
                    }
                    if self.check(&TokenKind::RightBracket) {
                        break;
                    }
                }
            }
            let close = self
                .consume(&TokenKind::RightBracket, "解构列表末尾须有右方括号")?
                .span
                .clone();
            return Ok(Pattern::new(
                PatternKind::List {
                    prefix,
                    rest,
                    suffix,
                },
                open.through(&close),
            ));
        }
        let (name, span) = self.identifier_token("解构模式此处须有绑定名、“_”或嵌套模式")?;
        if name == "_" {
            return Ok(Pattern::new(PatternKind::Wildcard, span));
        }
        let type_ref = self.optional_type_ref()?;
        let full_span = type_ref
            .as_ref()
            .map_or_else(|| span.clone(), |ty| span.through(&ty.span));
        Ok(Pattern::new(
            PatternKind::Identifier { name, type_ref },
            full_span,
        ))
    }

    fn parse_parameters(&mut self, allow_defaults: bool) -> Result<Vec<Parameter>, ParseError> {
        let mut params = Vec::new();
        let mut seen_default = false;
        let mut seen_variadic = false;
        if !self.check(&TokenKind::RightParen) {
            loop {
                if params.len() >= 255 {
                    return Err(self.error_here("函数至多可收 255 个参数"));
                }
                if seen_variadic {
                    return Err(self.error_here("变长参数须为最后一个参数"));
                }
                let variadic_span = if self.matches(&TokenKind::DotDotDot) {
                    Some(self.previous().span.clone())
                } else {
                    None
                };
                let variadic = variadic_span.is_some();
                let (param_name, param_span) = self.identifier_token("此处须有参数名")?;
                let type_ref = self.optional_type_ref()?;
                let default = if self.matches(&TokenKind::Be) {
                    if !allow_defaults {
                        return Err(self.error_previous("协之法签名不可含默认参数值"));
                    }
                    if variadic {
                        return Err(self.error_previous("变长参数不可设置默认值"));
                    }
                    seen_default = true;
                    Some(self.expression()?)
                } else {
                    if !variadic && seen_default {
                        return Err(ParseError {
                            message: "必选参数不可出现在默认参数之后".into(),
                            line: param_span.line,
                            column: param_span.column,
                            span: param_span,
                        });
                    }
                    None
                };
                if variadic {
                    seen_variadic = true;
                }
                let start_span = variadic_span.unwrap_or_else(|| param_span.clone());
                let end_span = default
                    .as_ref()
                    .map(|expr| expr.span.clone())
                    .or_else(|| type_ref.as_ref().map(|ty| ty.span.clone()))
                    .unwrap_or(param_span);
                params.push(Parameter {
                    name: param_name,
                    type_ref,
                    default,
                    variadic,
                    span: start_span.through(&end_span),
                });
                if !self.matches(&TokenKind::Comma) {
                    break;
                }
                if self.check(&TokenKind::RightParen) {
                    break;
                }
            }
        }
        Ok(params)
    }

    fn parse_type_params(&mut self) -> Result<Vec<TypeParam>, ParseError> {
        if !self.matches(&TokenKind::Less) {
            return Ok(Vec::new());
        }
        let mut params = Vec::new();
        let mut seen = HashSet::new();
        if self.check(&TokenKind::Greater)
            || self.check(&TokenKind::GreaterGreater)
            || self.check(&TokenKind::GreaterGreaterGreater)
        {
            return Err(self.error_here("泛型参数列表不可为空"));
        }
        loop {
            let (name, name_span) = self.identifier_token("泛型参数须为标识符")?;
            if !seen.insert(name.clone()) {
                return Err(ParseError {
                    message: format!("泛型参数“{name}”重复声明"),
                    line: name_span.line,
                    column: name_span.column,
                    span: name_span,
                });
            }
            let mut bounds = Vec::new();
            let mut end_span = name_span.clone();
            if self.matches(&TokenKind::Colon) {
                loop {
                    let bound = self.type_path("泛型约束“：”之后须有协路径")?;
                    end_span = bound.span.clone();
                    bounds.push(bound);
                    if !self.matches(&TokenKind::Plus) {
                        break;
                    }
                }
            }
            params.push(TypeParam {
                name,
                bounds,
                span: name_span.through(&end_span),
            });
            if !self.matches(&TokenKind::Comma) {
                break;
            }
        }
        self.consume_type_close_angle()?;
        Ok(params)
    }

    fn parse_optional_type_args(&mut self) -> Result<Vec<TypeRef>, ParseError> {
        if !self.matches(&TokenKind::Less) {
            return Ok(Vec::new());
        }
        let mut args = Vec::new();
        loop {
            let (kind, span) = self.type_union()?;
            args.push(TypeRef::new(kind, span));
            if !self.matches(&TokenKind::Comma) {
                break;
            }
        }
        self.consume_type_close_angle()?;
        Ok(args)
    }

    fn function_statement(&mut self, start: Span, is_async: bool) -> Result<Stmt, ParseError> {
        let (name, _) = self.identifier_token("“法”之后须有函数名")?;
        let type_params = self.parse_type_params()?;
        self.consume(&TokenKind::LeftParen, "函数名之后须有左括号")?;
        let params = self.parse_parameters(true)?;
        self.consume(&TokenKind::RightParen, "参数之后须有右括号")?;
        let return_type = self.optional_type_ref()?;
        self.consume(&TokenKind::Then, "函数正文之前须有“则”")?;
        let body = self.block_until(&[TokenKind::End])?;
        self.consume(&TokenKind::End, "函数末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(
            start,
            StmtKind::Function {
                name,
                type_params,
                params,
                return_type,
                body,
                is_async,
            },
        ))
    }

    fn class_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let (name, _) = self.identifier_token("“类”之后须有类名")?;
        let type_params = self.parse_type_params()?;
        let (superclass, superclass_args) = if self.matches(&TokenKind::Inherit) {
            let path = self.type_path("“承”之后须有父类路径")?;
            let args = self.parse_optional_type_args()?;
            (Some(path), args)
        } else {
            (None, Vec::new())
        };
        let mut protocols = Vec::new();
        let mut protocol_args = Vec::new();
        if self.matches(&TokenKind::Implements) {
            loop {
                protocols.push(self.type_path("“纳”之后须有协路径")?);
                protocol_args.push(self.parse_optional_type_args()?);
                if !self.matches(&TokenKind::Comma) {
                    break;
                }
            }
        }
        self.consume(&TokenKind::Then, "类正文之前须有“则”")?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        while !self.check(&TokenKind::End) && !self.check(&TokenKind::Eof) {
            let visibility = if self.matches(&TokenKind::Public) {
                Visibility::Public
            } else if self.matches(&TokenKind::Private) {
                Visibility::Private
            } else {
                Visibility::Public
            };
            let mut readonly = false;
            let mut is_static = false;
            loop {
                if self.matches(&TokenKind::Readonly) {
                    readonly = true;
                } else if self.matches(&TokenKind::Static) {
                    is_static = true;
                } else {
                    break;
                }
            }
            let is_async = self.matches(&TokenKind::Async);
            if self.matches(&TokenKind::Field) {
                if is_async {
                    return Err(self.error_previous("“异”只可修饰法"));
                }
                fields.push(self.field_declaration(
                    self.previous().span.clone(),
                    visibility,
                    readonly,
                    is_static,
                )?);
            } else if self.matches(&TokenKind::Function) {
                if readonly {
                    return Err(self.error_previous("“只”只能修饰域"));
                }
                let mut method = self.function_statement(self.previous().span.clone(), is_async)?;
                method.member_visibility = visibility;
                method.is_static = is_static;
                methods.push(method);
            } else {
                return Err(self.error_here("类正文中须声明“域”或“法”"));
            }
        }
        self.consume(&TokenKind::End, "类末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(
            start,
            StmtKind::Class {
                name,
                type_params,
                superclass,
                superclass_args,
                protocols,
                protocol_args,
                fields,
                methods,
            },
        ))
    }

    fn enum_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let (name, _) = self.identifier_token("“枚”之后须有枚举名")?;
        let type_params = self.parse_type_params()?;
        self.consume(&TokenKind::Then, "枚举正文之前须有“则”")?;
        let mut variants = Vec::new();
        let mut seen_variants = HashSet::new();
        let mut methods = Vec::new();
        while !self.check(&TokenKind::End) && !self.check(&TokenKind::Eof) {
            if matches!(
                self.peek().kind,
                TokenKind::Public
                    | TokenKind::Private
                    | TokenKind::Static
                    | TokenKind::Async
                    | TokenKind::Function
            ) {
                let visibility = if self.matches(&TokenKind::Public) {
                    Visibility::Public
                } else if self.matches(&TokenKind::Private) {
                    Visibility::Private
                } else {
                    Visibility::Public
                };
                let is_static = self.matches(&TokenKind::Static);
                let is_async = self.matches(&TokenKind::Async);
                self.consume(&TokenKind::Function, "枚成员修饰符之后须有“法”")?;
                let mut method = self.function_statement(self.previous().span.clone(), is_async)?;
                method.member_visibility = visibility;
                method.is_static = is_static;
                methods.push(method);
                continue;
            }
            let (variant_name, variant_span) = self.identifier_token("枚正文中须声明变体或“法”")?;
            if !seen_variants.insert(variant_name.clone()) {
                return Err(ParseError {
                    message: format!("枚举“{name}”中的变体“{variant_name}”重复声明"),
                    line: variant_span.line,
                    column: variant_span.column,
                    span: variant_span,
                });
            }
            let mut fields = Vec::new();
            let mut end_span = variant_span.clone();
            if self.matches(&TokenKind::LeftParen) {
                if !self.check(&TokenKind::RightParen) {
                    loop {
                        let field_start = self.peek().span.clone();
                        let (field_name, type_ref) =
                            if matches!(self.peek().kind, TokenKind::Identifier(_))
                                && matches!(self.peek_offset_kind(1), Some(TokenKind::Colon))
                            {
                                let (fname, _) = self.identifier_token("变体字段名须为标识符")?;
                                let ty = self
                                    .optional_type_ref()?
                                    .ok_or_else(|| self.error_here("变体字段须注明类型"))?;
                                (Some(fname), ty)
                            } else {
                                let (kind, span) = self.type_union()?;
                                (None, TypeRef::new(kind, span))
                            };
                        let field_span = field_start.through(&type_ref.span);
                        fields.push(EnumVariantField {
                            name: field_name,
                            type_ref,
                            span: field_span,
                        });
                        if !self.matches(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RightParen) {
                            break;
                        }
                    }
                }
                end_span = self
                    .consume(&TokenKind::RightParen, "枚举变体字段之后须有右括号")?
                    .span
                    .clone();
            }
            variants.push(EnumVariantDecl {
                name: variant_name,
                fields,
                span: variant_span.through(&end_span),
            });
            if !self.matches(&TokenKind::Comma)
                && !self.matches(&TokenKind::Semicolon)
                && !matches!(
                    self.peek().kind,
                    TokenKind::End
                        | TokenKind::Public
                        | TokenKind::Private
                        | TokenKind::Static
                        | TokenKind::Async
                        | TokenKind::Function
                )
            {
                return Err(self.error_here("枚举变体之间须以“，”或“；”分隔"));
            }
        }
        if variants.is_empty() {
            return Err(self.error_here("枚举至少须声明一个变体"));
        }
        self.consume(&TokenKind::End, "枚举末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(
            start,
            StmtKind::Enum {
                name,
                type_params,
                variants,
                methods,
            },
        ))
    }

    fn protocol_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let (name, _) = self.identifier_token("“协”之后须有协名")?;
        let type_params = self.parse_type_params()?;
        self.consume(&TokenKind::Then, "协正文之前须有“则”")?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        while !self.check(&TokenKind::End) && !self.check(&TokenKind::Eof) {
            let is_async = self.matches(&TokenKind::Async);
            if self.matches(&TokenKind::Field) {
                if is_async {
                    return Err(self.error_previous("“异”只可修饰法签名"));
                }
                fields.push(self.field_declaration(
                    self.previous().span.clone(),
                    Visibility::Public,
                    false,
                    false,
                )?);
            } else if self.matches(&TokenKind::Function) {
                methods.push(self.protocol_method(self.previous().span.clone(), is_async)?);
            } else {
                return Err(self.error_here("协正文中须有“域”或法签名"));
            }
        }
        self.consume(&TokenKind::End, "协末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(
            start,
            StmtKind::Protocol {
                name,
                type_params,
                fields,
                methods,
            },
        ))
    }

    fn field_declaration(
        &mut self,
        start: Span,
        visibility: Visibility,
        readonly: bool,
        is_static: bool,
    ) -> Result<FieldDecl, ParseError> {
        let (name, _) = self.identifier_token("“域”之后须有字段名")?;
        let type_ref = self
            .optional_type_ref()?
            .ok_or_else(|| self.error_here("域必须注明类型"))?;
        let initial = if self.matches(&TokenKind::Be) {
            Some(self.expression()?)
        } else {
            None
        };
        self.end_statement()?;
        Ok(FieldDecl {
            name,
            type_ref,
            initial,
            visibility,
            readonly,
            is_static,
            span: start.through(&self.previous().span),
        })
    }

    fn protocol_method(&mut self, start: Span, is_async: bool) -> Result<Stmt, ParseError> {
        let (name, _) = self.identifier_token("“法”之后须有签名名")?;
        let type_params = self.parse_type_params()?;
        self.consume(&TokenKind::LeftParen, "法签名名之后须有左括号")?;
        let params = self.parse_parameters(false)?;
        self.consume(&TokenKind::RightParen, "法签名参数之后须有右括号")?;
        let return_type = self.optional_type_ref()?;
        self.end_statement()?;
        Ok(self.stmt(
            start,
            StmtKind::Function {
                name,
                type_params,
                params,
                return_type,
                body: Vec::new(),
                is_async,
            },
        ))
    }

    fn import_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let path = match self.advance().kind.clone() {
            TokenKind::String(path) => path,
            _ => return Err(self.error_previous("“引”之后须有文字路径")),
        };
        if self.matches(&TokenKind::Be) || self.matches(&TokenKind::As) {
            let (alias, _) = self.identifier_token("“为”之后须有模块名")?;
            self.end_statement()?;
            return Ok(self.stmt(start, StmtKind::Import { path, alias }));
        }
        if matches!(&self.peek().kind, TokenKind::Identifier(word) if word == "取") {
            self.advance();
            let mut members = Vec::new();
            loop {
                let (name, name_span) = self.identifier_token("“取”之后须有成员名")?;
                let (alias, member_span) =
                    if self.matches(&TokenKind::Be) || self.matches(&TokenKind::As) {
                        let (alias, alias_span) =
                            self.identifier_token("“为”或“作”之后须有成员别名")?;
                        (alias, name_span.through(&alias_span))
                    } else {
                        (name.clone(), name_span)
                    };
                members.push(crate::ast::ImportMember {
                    name,
                    alias,
                    span: member_span,
                });
                if !self.matches(&TokenKind::Comma) {
                    break;
                }
            }
            self.end_statement()?;
            return Ok(self.stmt(start, StmtKind::import_members(path, &members)));
        }
        Err(self.error_here("模块路径之后须有“为”、“作”或“取”"))
    }

    fn statement(&mut self) -> Result<Stmt, ParseError> {
        if self.matches(&TokenKind::Set) {
            return self.set_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Print) {
            return self.print_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::If) {
            return self.if_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Match) {
            return self.match_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::While) {
            return self.while_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::For) {
            return self.for_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Break) {
            let start = self.previous().span.clone();
            self.end_statement()?;
            return Ok(self.stmt(start, StmtKind::Break));
        }
        if self.matches(&TokenKind::Continue) {
            let start = self.previous().span.clone();
            self.end_statement()?;
            return Ok(self.stmt(start, StmtKind::Continue));
        }
        if self.matches(&TokenKind::Try) {
            return self.try_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Throw) {
            return self.throw_statement(self.previous().span.clone());
        }
        if self.matches(&TokenKind::Return) {
            return self.return_statement(self.previous().span.clone());
        }
        let start = self.peek().span.clone();
        let expression = self.expression()?;
        if let Some(operator) = self.take_compound_assign_operator() {
            if !matches!(
                expression.kind,
                ExprKind::Variable(_) | ExprKind::Get { .. } | ExprKind::Index { .. }
            ) {
                return Err(self.error_previous("复合赋值只能改写变量、字段或下标"));
            }
            let value = self.expression()?;
            self.end_statement()?;
            return Ok(self.stmt(
                start,
                StmtKind::CompoundSet {
                    target: expression,
                    operator,
                    value,
                },
            ));
        }
        self.end_statement()?;
        Ok(self.stmt(start, StmtKind::Expression(expression)))
    }

    fn take_compound_assign_operator(&mut self) -> Option<TokenKind> {
        let operator = match &self.peek().kind {
            TokenKind::PlusEqual => TokenKind::Plus,
            TokenKind::MinusEqual => TokenKind::Minus,
            TokenKind::StarEqual => TokenKind::Star,
            TokenKind::SlashEqual => TokenKind::Slash,
            TokenKind::PercentEqual => TokenKind::Percent,
            TokenKind::AmpersandEqual => TokenKind::Ampersand,
            TokenKind::PipeEqual => TokenKind::Pipe,
            TokenKind::CaretEqual => TokenKind::Caret,
            TokenKind::LessLessEqual => TokenKind::LessLess,
            TokenKind::GreaterGreaterEqual => TokenKind::GreaterGreater,
            TokenKind::GreaterGreaterGreaterEqual => TokenKind::GreaterGreaterGreater,
            _ => return None,
        };
        self.advance();
        Some(operator)
    }

    fn set_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let target = self.with_expression_depth(Self::call)?.expr;
        if !matches!(
            target.kind,
            ExprKind::Variable(_) | ExprKind::Get { .. } | ExprKind::Index { .. }
        ) {
            return Err(self.error_previous("“置”只能改写变量、字段或下标"));
        }
        self.consume(&TokenKind::Be, "改写目标之后须有“为”")?;
        let value = self.expression()?;
        self.end_statement()?;
        Ok(self.stmt(start, StmtKind::Set { target, value }))
    }

    fn print_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let value = self.expression()?;
        self.end_statement()?;
        Ok(self.stmt(start, StmtKind::Print(value)))
    }

    fn if_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let condition = self.expression()?;
        self.consume(&TokenKind::Then, "条件之后须有“则”")?;
        let then_branch =
            self.block_until(&[TokenKind::ElseIf, TokenKind::Else, TokenKind::End])?;
        let mut else_if_branches = Vec::new();
        while self.matches(&TokenKind::ElseIf) {
            let elif_condition = self.expression()?;
            self.consume(&TokenKind::Then, "条件之后须有“则”")?;
            let elif_body =
                self.block_until(&[TokenKind::ElseIf, TokenKind::Else, TokenKind::End])?;
            else_if_branches.push((elif_condition, elif_body));
        }
        let else_branch = if self.matches(&TokenKind::Else) {
            self.block_until(&[TokenKind::End])?
        } else {
            Vec::new()
        };
        self.consume(&TokenKind::End, "判断末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(
            start,
            StmtKind::If {
                condition,
                then_branch,
                else_if_branches,
                else_branch,
            },
        ))
    }

    fn while_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let condition = self.expression()?;
        self.consume(&TokenKind::Then, "循环条件之后须有“则”")?;
        let body = self.block_until(&[TokenKind::End])?;
        self.consume(&TokenKind::End, "循环末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(start, StmtKind::While { condition, body }))
    }

    fn for_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let (name, _) = self.identifier_token("“逐”之后须有迭代变量名")?;
        let type_ref = self.optional_type_ref()?;
        self.consume(&TokenKind::In, "迭代变量之后须有“于”")?;
        let iterable = self.expression()?;
        self.consume(&TokenKind::Then, "迭代对象之后须有“则”")?;
        let body = self.block_until(&[TokenKind::End])?;
        self.consume(&TokenKind::End, "逐循环末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(
            start,
            StmtKind::For {
                name,
                type_ref,
                iterable,
                body,
            },
        ))
    }

    fn try_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        self.consume(&TokenKind::Then, "“试”之后须有“则”")?;
        let try_branch =
            self.block_until(&[TokenKind::Catch, TokenKind::Finally, TokenKind::End])?;
        let (error_name, catch_branch) = if self.matches(&TokenKind::Catch) {
            let (error_name, _) = self.identifier_token("“救”之后须有错误变量名")?;
            self.consume(&TokenKind::Then, "错误变量之后须有“则”")?;
            let catch_branch = self.block_until(&[TokenKind::Finally, TokenKind::End])?;
            (Some(error_name), catch_branch)
        } else {
            (None, Vec::new())
        };
        let finally_branch = if self.matches(&TokenKind::Finally) {
            self.consume(&TokenKind::Then, "“终了”之后须有“则”")?;
            Some(self.block_until(&[TokenKind::End])?)
        } else {
            None
        };
        if error_name.is_none() && finally_branch.is_none() {
            return Err(self.error_here("“试”必须有“救”或“终了”分支"));
        }
        self.consume(&TokenKind::End, "“试”语句末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(
            start,
            StmtKind::Try {
                try_branch,
                error_name,
                catch_branch,
                finally_branch,
            },
        ))
    }

    fn throw_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let value = self.expression()?;
        self.end_statement()?;
        Ok(self.stmt(start, StmtKind::Throw(value)))
    }

    fn return_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let value = if self.check(&TokenKind::Semicolon) {
            None
        } else {
            Some(self.expression()?)
        };
        self.end_statement()?;
        Ok(self.stmt(start, StmtKind::Return(value)))
    }

    fn block_until(&mut self, endings: &[TokenKind]) -> Result<Vec<Stmt>, ParseError> {
        self.scope_depth += 1;
        let result = (|| {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::Eof) && !endings.iter().any(|kind| self.check(kind)) {
                statements.push(self.declaration()?);
            }
            Ok(statements)
        })();
        self.scope_depth -= 1;
        result
    }

    fn expression(&mut self) -> Result<Expr, ParseError> {
        Ok(self.parsed_expression()?.expr)
    }

    fn parsed_expression(&mut self) -> Result<ParsedExpr, ParseError> {
        self.with_expression_depth(|parser| parser.parse_precedence(1))
    }

    fn parse_precedence(&mut self, min_prec: u8) -> Result<ParsedExpr, ParseError> {
        let mut expr = self.unary()?;
        loop {
            if self.check(&TokenKind::Is) {
                const TYPE_TEST_PREC: u8 = 4;
                if TYPE_TEST_PREC < min_prec {
                    break;
                }
                self.advance();
                let (kind, type_span) = self.type_union().map_err(|mut error| {
                    error.message = "“是”之后须有完整类型".into();
                    error
                })?;
                let span = expr.expr.span.through(&type_span);
                let depth = expr.depth.saturating_add(1);
                expr = self.parsed_expr(
                    ExprKind::TypeTest {
                        value: Box::new(expr.expr),
                        type_ref: TypeRef::new(kind, type_span),
                    },
                    span,
                    depth,
                )?;
                continue;
            }
            let Some(prec) = Self::infix_precedence(&self.peek().kind) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            let operator = self.advance().kind.clone();
            let right = self.parse_precedence(prec + 1)?;
            let span = expr.expr.span.through(&right.expr.span);
            let depth = expr.depth.max(right.depth).saturating_add(1);
            expr = self.parsed_chain_expr(
                ExprKind::Binary {
                    left: Box::new(expr.expr),
                    operator,
                    right: Box::new(right.expr),
                },
                span,
                depth,
            )?;
        }
        Ok(expr)
    }

    fn infix_precedence(kind: &TokenKind) -> Option<u8> {
        Some(match kind {
            TokenKind::Or => 1,
            TokenKind::And => 2,
            TokenKind::EqualEqual | TokenKind::BangEqual => 3,
            TokenKind::Greater
            | TokenKind::GreaterEqual
            | TokenKind::Less
            | TokenKind::LessEqual => 5,
            TokenKind::Pipe => 6,
            TokenKind::Caret => 7,
            TokenKind::Ampersand => 8,
            TokenKind::LessLess | TokenKind::GreaterGreater | TokenKind::GreaterGreaterGreater => 9,
            TokenKind::Plus | TokenKind::Minus => 10,
            TokenKind::Star | TokenKind::Slash | TokenKind::FloorDiv | TokenKind::Percent => 11,
            _ => return None,
        })
    }

    fn unary(&mut self) -> Result<ParsedExpr, ParseError> {
        if self.matches(&TokenKind::Await) {
            let start = self.previous().span.clone();
            let task = self.with_expression_depth(Self::unary)?;
            let span = start.through(&task.expr.span);
            let depth = task.depth.saturating_add(1);
            return self.parsed_expr(
                ExprKind::Await {
                    task: Box::new(task.expr),
                },
                span,
                depth,
            );
        }
        if self.matches(&TokenKind::Bang)
            || self.matches(&TokenKind::Not)
            || self.matches(&TokenKind::Minus)
            || self.matches(&TokenKind::Tilde)
        {
            let operator_token = self.previous().clone();
            if operator_token.kind == TokenKind::Minus
                && matches!(
                    self.peek().kind,
                    TokenKind::Number(value) if value == (i64::MIN.unsigned_abs() as f64)
                )
                && is_int_min_magnitude_token(self.peek())
            {
                let num_token = self.advance().clone();
                let span = operator_token.span.through(&num_token.span);
                return self.parsed_expr(ExprKind::Literal(Literal::Int(i64::MIN)), span, 1);
            }
            let right = self.with_expression_depth(Self::unary)?;
            let span = operator_token.span.through(&right.expr.span);
            let depth = right.depth.saturating_add(1);
            return self.parsed_expr(
                ExprKind::Unary {
                    operator: operator_token.kind,
                    right: Box::new(right.expr),
                },
                span,
                depth,
            );
        }
        self.call()
    }

    fn call(&mut self) -> Result<ParsedExpr, ParseError> {
        let mut expr = self.primary()?;
        loop {
            if self.matches(&TokenKind::LeftParen) {
                let mut arguments = Vec::new();
                if !self.check(&TokenKind::RightParen) {
                    loop {
                        if arguments.len() >= 255 {
                            return Err(self.error_here("一次调用至多可传 255 个参数"));
                        }
                        arguments.push(self.parsed_expression()?);
                        if !self.matches(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RightParen) {
                            break;
                        }
                    }
                }
                let close = self
                    .consume(&TokenKind::RightParen, "实参之后须有右括号")?
                    .span
                    .clone();
                let span = expr.expr.span.through(&close);
                let depth = arguments
                    .iter()
                    .map(|argument| argument.depth)
                    .max()
                    .unwrap_or(0)
                    .max(expr.depth)
                    .saturating_add(1);
                expr = self.parsed_chain_expr(
                    ExprKind::Call {
                        callee: Box::new(expr.expr),
                        arguments: arguments
                            .into_iter()
                            .map(|argument| argument.expr)
                            .collect(),
                    },
                    span,
                    depth,
                )?;
            } else if self.matches(&TokenKind::Dot) {
                let (name, name_span) = self.identifier_token("点号之后须有成员名")?;
                let span = expr.expr.span.through(&name_span);
                let depth = expr.depth.saturating_add(1);
                expr = self.parsed_chain_expr(
                    ExprKind::Get {
                        object: Box::new(expr.expr),
                        name,
                    },
                    span,
                    depth,
                )?;
            } else if self.matches(&TokenKind::LeftBracket) {
                expr = self.index_or_slice(expr)?;
            } else if matches!(expr.expr.kind, ExprKind::Variable(_) | ExprKind::Get { .. })
                && self.check(&TokenKind::Less)
                && self.looks_like_explicit_type_args()
            {
                self.advance(); // consume '<'
                let mut type_args = Vec::new();
                loop {
                    let (kind, span) = self.type_union()?;
                    type_args.push(TypeRef::new(kind, span));
                    if !self.matches(&TokenKind::Comma) {
                        break;
                    }
                }
                let close = self.consume_type_close_angle()?;
                let span = expr.expr.span.through(&close);
                let depth = expr.depth.saturating_add(1);
                expr = self.parsed_chain_expr(
                    ExprKind::TypeApply {
                        target: Box::new(expr.expr),
                        type_args,
                    },
                    span,
                    depth,
                )?;
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn looks_like_explicit_type_args(&self) -> bool {
        if !matches!(self.peek().kind, TokenKind::Less) {
            return false;
        }
        let mut idx = self.current + 1;
        let mut angle_depth: usize = 1;
        let mut paren_depth: usize = 0;
        let mut saw_token = false;
        while idx < self.tokens.len() {
            match &self.tokens[idx].kind {
                TokenKind::Less => {
                    angle_depth += 1;
                    saw_token = true;
                }
                TokenKind::Greater => {
                    if !saw_token {
                        return false;
                    }
                    angle_depth -= 1;
                    if angle_depth == 0 {
                        if paren_depth != 0 {
                            return false;
                        }
                        return matches!(
                            self.tokens.get(idx + 1).map(|t| &t.kind),
                            Some(TokenKind::LeftParen | TokenKind::Dot)
                        );
                    }
                }
                TokenKind::GreaterGreater => {
                    if !saw_token || angle_depth < 2 {
                        return false;
                    }
                    angle_depth -= 2;
                    if angle_depth == 0 {
                        if paren_depth != 0 {
                            return false;
                        }
                        return matches!(
                            self.tokens.get(idx + 1).map(|t| &t.kind),
                            Some(TokenKind::LeftParen | TokenKind::Dot)
                        );
                    }
                }
                TokenKind::GreaterGreaterGreater => {
                    if !saw_token || angle_depth < 3 {
                        return false;
                    }
                    angle_depth -= 3;
                    if angle_depth == 0 {
                        if paren_depth != 0 {
                            return false;
                        }
                        return matches!(
                            self.tokens.get(idx + 1).map(|t| &t.kind),
                            Some(TokenKind::LeftParen | TokenKind::Dot)
                        );
                    }
                }
                TokenKind::LeftParen => {
                    paren_depth += 1;
                    saw_token = true;
                }
                TokenKind::RightParen => {
                    if paren_depth == 0 {
                        return false;
                    }
                    paren_depth -= 1;
                }
                TokenKind::Identifier(_)
                | TokenKind::Nil
                | TokenKind::Class
                | TokenKind::Enum
                | TokenKind::Function
                | TokenKind::Dot
                | TokenKind::Comma
                | TokenKind::Pipe
                | TokenKind::Question
                | TokenKind::Colon => {
                    saw_token = true;
                }
                _ => return false,
            }
            idx += 1;
        }
        false
    }

    fn match_statement(&mut self, start: Span) -> Result<Stmt, ParseError> {
        let subject = self.expression()?;
        self.consume(&TokenKind::Then, "“匹”目标之后须有“则”")?;
        let arms = self.parse_match_arms(false)?;
        self.consume(&TokenKind::End, "“匹”语句末尾须有“终”")?;
        self.matches(&TokenKind::Semicolon);
        Ok(self.stmt(start, StmtKind::Match { subject, arms }))
    }

    fn match_expression(&mut self, start: Span) -> Result<ParsedExpr, ParseError> {
        let subject = self.parsed_expression()?;
        self.consume(&TokenKind::Then, "“匹”目标之后须有“则”")?;
        let arms = self.parse_match_arms(true)?;
        let close = self
            .consume(&TokenKind::End, "“匹”表达式末尾须有“终”")?
            .span
            .clone();
        self.parsed_expr(
            ExprKind::Match {
                subject: Box::new(subject.expr),
                arms,
            },
            start.through(&close),
            subject.depth.saturating_add(1),
        )
    }

    fn parse_match_arms(&mut self, is_expr: bool) -> Result<Vec<MatchArm>, ParseError> {
        let mut arms = Vec::new();
        while !self.check(&TokenKind::End) && !self.check(&TokenKind::Eof) {
            let arm_start = self
                .consume(&TokenKind::Case, "“匹”分支须以“案”开头")?
                .span
                .clone();
            let pattern = self.match_pattern(0)?;
            let guard = if self.matches(&TokenKind::If) {
                Some(self.expression()?)
            } else {
                None
            };
            let body = if self.matches(&TokenKind::FatArrow) {
                if is_expr {
                    let expr = self.expression()?;
                    let _ = self.matches(&TokenKind::Semicolon) || self.matches(&TokenKind::Comma);
                    MatchArmBody::Expr(Box::new(expr))
                } else {
                    let stmt = self.declaration()?;
                    MatchArmBody::Stmt(Box::new(stmt))
                }
            } else if self.matches(&TokenKind::Then) {
                let stmts = self.block_until(&[TokenKind::End])?;
                self.consume(&TokenKind::End, "“案”分支块末尾须有“终”")?;
                let _ = self.matches(&TokenKind::Semicolon) || self.matches(&TokenKind::Comma);
                MatchArmBody::Block(stmts)
            } else {
                return Err(self.error_here("“案”模式之后须有“=>”或“则”"));
            };
            let arm_span = arm_start.through(&self.previous().span);
            arms.push(MatchArm {
                pattern,
                guard,
                body,
                span: arm_span,
            });
        }
        if arms.is_empty() {
            return Err(self.error_here("“匹”至少须包含一个“案”分支"));
        }
        Ok(arms)
    }

    fn match_pattern(&mut self, depth: usize) -> Result<Pattern, ParseError> {
        if depth >= MAX_SYNTAX_DEPTH {
            return Err(self.error_here(SYNTAX_DEPTH_ERROR));
        }
        let first = self.match_pattern_atom(depth)?;
        if !self.check(&TokenKind::Pipe) {
            self.validate_match_pattern_no_duplicates(&first)?;
            return Ok(first);
        }
        let mut alts = vec![first];
        while self.matches(&TokenKind::Pipe) {
            alts.push(self.match_pattern_atom(depth)?);
        }
        let first_names: BTreeSet<String> = alts[0]
            .bound_names()
            .into_iter()
            .map(|(n, _)| n.to_string())
            .collect();
        for alt in &alts {
            self.validate_match_pattern_no_duplicates(alt)?;
            let names: BTreeSet<String> = alt
                .bound_names()
                .into_iter()
                .map(|(n, _)| n.to_string())
                .collect();
            if names != first_names {
                return Err(ParseError {
                    message: "或模式“|”各分支必须绑定相同的变量名".into(),
                    line: alt.span.line,
                    column: alt.span.column,
                    span: alt.span.clone(),
                });
            }
        }
        let span = alts
            .first()
            .expect("at least one alt")
            .span
            .through(&alts.last().expect("at least one alt").span);
        Ok(Pattern::new(PatternKind::Or(alts), span))
    }

    fn validate_match_pattern_no_duplicates(&self, pattern: &Pattern) -> Result<(), ParseError> {
        let mut seen = HashSet::new();
        for (name, span) in pattern.bound_names() {
            if !seen.insert(name) {
                return Err(ParseError {
                    message: format!("匹配模式中变量名“{name}”重复"),
                    line: span.line,
                    column: span.column,
                    span: span.clone(),
                });
            }
        }
        Ok(())
    }

    fn match_pattern_atom(&mut self, depth: usize) -> Result<Pattern, ParseError> {
        if depth >= MAX_SYNTAX_DEPTH {
            return Err(self.error_here(SYNTAX_DEPTH_ERROR));
        }
        let token = self.peek().clone();
        match &token.kind {
            TokenKind::Int(v) => {
                let value = *v;
                let span = self.advance().span.clone();
                Ok(Pattern::new(
                    PatternKind::Literal(Literal::Int(value)),
                    span,
                ))
            }
            TokenKind::Number(v) => {
                let value = *v;
                let span = self.advance().span.clone();
                Ok(Pattern::new(
                    PatternKind::Literal(Literal::Number(value)),
                    span,
                ))
            }
            TokenKind::Minus => {
                let minus_span = self.advance().span.clone();
                let next = self.advance().clone();
                let full_span = minus_span.through(&next.span);
                match next.kind {
                    TokenKind::Int(v) => Ok(Pattern::new(
                        PatternKind::Literal(Literal::Int(v.wrapping_neg())),
                        full_span,
                    )),
                    TokenKind::Number(v) if v == (i64::MIN.unsigned_abs() as f64) => Ok(
                        Pattern::new(PatternKind::Literal(Literal::Int(i64::MIN)), full_span),
                    ),
                    TokenKind::Number(v) => Ok(Pattern::new(
                        PatternKind::Literal(Literal::Number(-v)),
                        full_span,
                    )),
                    _ => Err(ParseError {
                        message: "模式中负号“-”之后须有数字字面量".into(),
                        line: next.line,
                        column: next.column,
                        span: next.span,
                    }),
                }
            }
            TokenKind::String(s) => {
                let value = s.clone();
                let span = self.advance().span.clone();
                Ok(Pattern::new(
                    PatternKind::Literal(Literal::String(value)),
                    span,
                ))
            }
            TokenKind::True => {
                let span = self.advance().span.clone();
                Ok(Pattern::new(
                    PatternKind::Literal(Literal::Bool(true)),
                    span,
                ))
            }
            TokenKind::False => {
                let span = self.advance().span.clone();
                Ok(Pattern::new(
                    PatternKind::Literal(Literal::Bool(false)),
                    span,
                ))
            }
            TokenKind::Nil => {
                let span = self.advance().span.clone();
                Ok(Pattern::new(PatternKind::Literal(Literal::Nil), span))
            }
            TokenKind::LeftParen => {
                let open = self.advance().span.clone();
                if self.check(&TokenKind::RightParen) {
                    return Err(self.error_here("模式元组至少须有一项"));
                }
                let first = self.match_pattern(depth + 1)?;
                if !self.matches(&TokenKind::Comma) {
                    self.consume(&TokenKind::RightParen, "模式括号末尾须有右括号")?;
                    return Ok(first);
                }
                let mut items = vec![first];
                while !self.check(&TokenKind::RightParen) {
                    items.push(self.match_pattern(depth + 1)?);
                    if !self.matches(&TokenKind::Comma) {
                        break;
                    }
                }
                let close = self
                    .consume(&TokenKind::RightParen, "模式元组末尾须有右括号")?
                    .span
                    .clone();
                Ok(Pattern::new(
                    PatternKind::Tuple(items),
                    open.through(&close),
                ))
            }
            TokenKind::LeftBracket => {
                let open = self.advance().span.clone();
                let mut prefix = Vec::new();
                let mut rest: Option<Box<Pattern>> = None;
                let mut suffix = Vec::new();
                if !self.check(&TokenKind::RightBracket) {
                    loop {
                        if self.matches(&TokenKind::DotDotDot) {
                            let dots_span = self.previous().span.clone();
                            if rest.is_some() {
                                return Err(
                                    self.error_previous("列表模式最多只能有一个“...”剩余项")
                                );
                            }
                            let (name, name_span) =
                                self.identifier_token("“...”之后须有绑定名或“_”")?;
                            if name == "_" {
                                rest = Some(Box::new(Pattern::new(
                                    PatternKind::Wildcard,
                                    dots_span.through(&name_span),
                                )));
                            } else {
                                let type_ref = self.optional_type_ref()?;
                                let end_span = type_ref
                                    .as_ref()
                                    .map_or_else(|| name_span.clone(), |ty| ty.span.clone());
                                rest = Some(Box::new(Pattern::new(
                                    PatternKind::Identifier { name, type_ref },
                                    dots_span.through(&end_span),
                                )));
                            }
                        } else {
                            let item = self.match_pattern(depth + 1)?;
                            if rest.is_some() {
                                suffix.push(item);
                            } else {
                                prefix.push(item);
                            }
                        }
                        if !self.matches(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RightBracket) {
                            break;
                        }
                    }
                }
                let close = self
                    .consume(&TokenKind::RightBracket, "列表模式末尾须有右方括号")?
                    .span
                    .clone();
                Ok(Pattern::new(
                    PatternKind::List {
                        prefix,
                        rest,
                        suffix,
                    },
                    open.through(&close),
                ))
            }
            TokenKind::Dot => {
                let dot_span = self.advance().span.clone();
                let (variant, variant_span) =
                    self.identifier_token("简写变体模式“.”之后须有变体名")?;
                let (args, end_span) = self.parse_variant_pattern_args(depth, variant_span)?;
                Ok(Pattern::new(
                    PatternKind::Variant {
                        enum_path: None,
                        variant,
                        args,
                    },
                    dot_span.through(&end_span),
                ))
            }
            TokenKind::Identifier(_) => {
                let (name, span) = self.identifier_token("模式此处须有标识符")?;
                if name == "_" {
                    if let Some(type_ref) = self.optional_type_ref()? {
                        let full_span = span.through(&type_ref.span);
                        return Ok(Pattern::new(
                            PatternKind::WildcardTyped(type_ref),
                            full_span,
                        ));
                    }
                    return Ok(Pattern::new(PatternKind::Wildcard, span));
                }
                if self.check(&TokenKind::Dot) {
                    let mut segments = vec![TypePathSegment {
                        name,
                        span: span.clone(),
                    }];
                    while self.matches(&TokenKind::Dot) {
                        let (seg_name, seg_span) =
                            self.identifier_token("变体模式“.”之后须有名称")?;
                        segments.push(TypePathSegment {
                            name: seg_name,
                            span: seg_span,
                        });
                    }
                    let last = segments.pop().expect("at least two segments");
                    let enum_path = TypePath::new(segments);
                    let (args, end_span) =
                        self.parse_variant_pattern_args(depth, last.span.clone())?;
                    return Ok(Pattern::new(
                        PatternKind::Variant {
                            enum_path: Some(enum_path),
                            variant: last.name,
                            args,
                        },
                        span.through(&end_span),
                    ));
                }
                if self.check(&TokenKind::LeftParen) {
                    let (args, end_span) = self.parse_variant_pattern_args(depth, span.clone())?;
                    return Ok(Pattern::new(
                        PatternKind::Variant {
                            enum_path: None,
                            variant: name,
                            args,
                        },
                        span.through(&end_span),
                    ));
                }
                let type_ref = self.optional_type_ref()?;
                let full_span = type_ref
                    .as_ref()
                    .map_or_else(|| span.clone(), |ty| span.through(&ty.span));
                Ok(Pattern::new(
                    PatternKind::Identifier { name, type_ref },
                    full_span,
                ))
            }
            _ => Err(self.error_here("此处须有匹配模式")),
        }
    }

    fn parse_variant_pattern_args(
        &mut self,
        depth: usize,
        default_end: Span,
    ) -> Result<(Vec<Pattern>, Span), ParseError> {
        if !self.matches(&TokenKind::LeftParen) {
            return Ok((Vec::new(), default_end));
        }
        let mut args = Vec::new();
        if !self.check(&TokenKind::RightParen) {
            loop {
                args.push(self.match_pattern(depth + 1)?);
                if !self.matches(&TokenKind::Comma) {
                    break;
                }
                if self.check(&TokenKind::RightParen) {
                    break;
                }
            }
        }
        let close = self
            .consume(&TokenKind::RightParen, "变体模式参数末尾须有右括号")?
            .span
            .clone();
        Ok((args, close))
    }

    fn index_or_slice(&mut self, object: ParsedExpr) -> Result<ParsedExpr, ParseError> {
        if self.matches(&TokenKind::Colon) {
            let end = if self.check(&TokenKind::RightBracket) {
                None
            } else {
                Some(self.parsed_expression()?)
            };
            let close = self
                .consume(&TokenKind::RightBracket, "切片末尾须有右方括号")?
                .span
                .clone();
            let span = object.expr.span.through(&close);
            let depth = end
                .as_ref()
                .map_or(object.depth, |end| object.depth.max(end.depth))
                .saturating_add(1);
            return self.parsed_expr(
                ExprKind::Slice {
                    object: Box::new(object.expr),
                    start: None,
                    end: end.map(|end| Box::new(end.expr)),
                },
                span,
                depth,
            );
        }

        let first = self.parsed_expression()?;
        if self.matches(&TokenKind::Colon) {
            let end = if self.check(&TokenKind::RightBracket) {
                None
            } else {
                Some(self.parsed_expression()?)
            };
            let close = self
                .consume(&TokenKind::RightBracket, "切片末尾须有右方括号")?
                .span
                .clone();
            let span = object.expr.span.through(&close);
            let depth = object
                .depth
                .max(first.depth)
                .max(end.as_ref().map_or(0, |end| end.depth))
                .saturating_add(1);
            self.parsed_expr(
                ExprKind::Slice {
                    object: Box::new(object.expr),
                    start: Some(Box::new(first.expr)),
                    end: end.map(|end| Box::new(end.expr)),
                },
                span,
                depth,
            )
        } else {
            let close = self
                .consume(&TokenKind::RightBracket, "下标之后须有右方括号")?
                .span
                .clone();
            let span = object.expr.span.through(&close);
            let depth = object.depth.max(first.depth).saturating_add(1);
            self.parsed_expr(
                ExprKind::Index {
                    object: Box::new(object.expr),
                    index: Box::new(first.expr),
                },
                span,
                depth,
            )
        }
    }

    fn primary(&mut self) -> Result<ParsedExpr, ParseError> {
        if self.check(&TokenKind::Eof) {
            return Err(self.error_here("此处应有数值、文字、变量或括号表达式"));
        }
        let token = self.advance().clone();
        let span = token.span.clone();
        match token.kind {
            TokenKind::False => self.parsed_expr(ExprKind::Literal(Literal::Bool(false)), span, 1),
            TokenKind::True => self.parsed_expr(ExprKind::Literal(Literal::Bool(true)), span, 1),
            TokenKind::Nil => self.parsed_expr(ExprKind::Literal(Literal::Nil), span, 1),
            TokenKind::Int(value) => {
                self.parsed_expr(ExprKind::Literal(Literal::Int(value)), span, 1)
            }
            TokenKind::Number(value) => {
                self.parsed_expr(ExprKind::Literal(Literal::Number(value)), span, 1)
            }
            TokenKind::String(value) => {
                self.parsed_expr(ExprKind::Literal(Literal::String(value)), span, 1)
            }
            TokenKind::InterpString(parts) => self.interp_string_expression(parts, span),
            TokenKind::Function => self.lambda_expression(span, false),
            TokenKind::Async => {
                self.consume(&TokenKind::Function, "“异”之后须有“法”")?;
                self.lambda_expression(span, true)
            }
            TokenKind::Match => self.match_expression(span),
            TokenKind::Identifier(name) => self.parsed_expr(ExprKind::Variable(name), span, 1),
            TokenKind::This => self.parsed_expr(ExprKind::This, span, 1),
            TokenKind::Super => {
                self.consume(&TokenKind::Dot, "“父”之后须以点号指定父类方法")?;
                let (method, method_span) = self.identifier_token("“父.”之后须有父类方法名")?;
                self.parsed_expr(ExprKind::Super { method }, span.through(&method_span), 1)
            }
            TokenKind::LeftBracket => self.list_literal(span),
            TokenKind::LeftBrace => self.map_literal(span),
            TokenKind::LeftParen => self.group_or_tuple(span),
            _ => Err(ParseError {
                message: "此处应有数值、文字、变量或括号表达式".into(),
                line: span.line,
                column: span.column,
                span,
            }),
        }
    }

    fn interp_string_expression(
        &mut self,
        parts: Vec<InterpTokenPart>,
        span: Span,
    ) -> Result<ParsedExpr, ParseError> {
        let mut parsed_parts = Vec::with_capacity(parts.len());
        let mut max_depth = 0usize;
        for part in parts {
            match part {
                InterpTokenPart::Literal(text) => {
                    parsed_parts.push(InterpolationPart::Literal(text));
                }
                InterpTokenPart::Expr {
                    source,
                    line,
                    column,
                } => {
                    let tokens =
                        crate::lexer::scan_fragment(&source, span.source.clone(), line, column)
                            .map_err(|error| ParseError {
                                message: error.message,
                                line: error.line,
                                column: error.column,
                                span: error.span,
                            })?;
                    let mut sub = Parser {
                        tokens,
                        current: 0,
                        scope_depth: self.scope_depth,
                        statement_depth: self.statement_depth,
                        expression_depth: self.expression_depth,
                        type_depth: self.type_depth,
                    };
                    let expr = sub.parsed_expression()?;
                    if !sub.check(&TokenKind::Eof) {
                        return Err(sub.error_here("插值占位中只能包含单个表达式"));
                    }
                    max_depth = max_depth.max(expr.depth);
                    parsed_parts.push(InterpolationPart::Expr(Box::new(expr.expr)));
                }
            }
        }
        self.parsed_expr(
            ExprKind::StringInterpolation(parsed_parts),
            span,
            max_depth.saturating_add(1),
        )
    }

    fn lambda_expression(&mut self, start: Span, is_async: bool) -> Result<ParsedExpr, ParseError> {
        self.consume(&TokenKind::LeftParen, "匿名法“法”之后须有左括号")?;
        let params = self.parse_parameters(true)?;
        self.consume(&TokenKind::RightParen, "匿名法参数之后须有右括号")?;
        let return_type = self.optional_type_ref()?;
        if self.matches(&TokenKind::FatArrow) {
            let body = self.parsed_expression()?;
            let span = start.through(&body.expr.span);
            let depth = body.depth.saturating_add(1);
            return self.parsed_expr(
                ExprKind::Lambda {
                    params,
                    return_type,
                    body: LambdaBody::Expr(Box::new(body.expr)),
                    is_async,
                },
                span,
                depth,
            );
        }
        if self.matches(&TokenKind::Then) {
            let body = self.block_until(&[TokenKind::End])?;
            let close = self
                .consume(&TokenKind::End, "匿名法正文末尾须有“终”")?
                .span
                .clone();
            return self.parsed_expr(
                ExprKind::Lambda {
                    params,
                    return_type,
                    body: LambdaBody::Block(body),
                    is_async,
                },
                start.through(&close),
                1,
            );
        }
        Err(self.error_here("匿名法参数之后须有“=>”或“则”"))
    }

    fn group_or_tuple(&mut self, open: Span) -> Result<ParsedExpr, ParseError> {
        if self.check(&TokenKind::RightParen) {
            return Err(self.error_here("空元组请写为“元组（）”尚未支持；元组至少须有一项"));
        }
        let first = self.parsed_expression()?;
        if !self.matches(&TokenKind::Comma) {
            self.consume(&TokenKind::RightParen, "表达式之后须有右括号")?;
            return Ok(first);
        }

        let mut items = vec![first];
        while !self.check(&TokenKind::RightParen) {
            items.push(self.parsed_expression()?);
            if !self.matches(&TokenKind::Comma) {
                break;
            }
        }
        let close = self
            .consume(&TokenKind::RightParen, "元组末尾须有右括号")?
            .span
            .clone();
        let depth = items
            .iter()
            .map(|item| item.depth)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.parsed_expr(
            ExprKind::Tuple(items.into_iter().map(|item| item.expr).collect()),
            open.through(&close),
            depth,
        )
    }

    fn list_literal(&mut self, open: Span) -> Result<ParsedExpr, ParseError> {
        let mut items = Vec::new();
        if !self.check(&TokenKind::RightBracket) {
            loop {
                items.push(self.parsed_expression()?);
                if !self.matches(&TokenKind::Comma) {
                    break;
                }
                if self.check(&TokenKind::RightBracket) {
                    break;
                }
            }
        }
        let close = self
            .consume(&TokenKind::RightBracket, "列末尾须有右方括号")?
            .span
            .clone();
        let depth = items
            .iter()
            .map(|item| item.depth)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.parsed_expr(
            ExprKind::List(items.into_iter().map(|item| item.expr).collect()),
            open.through(&close),
            depth,
        )
    }

    fn map_literal(&mut self, open: Span) -> Result<ParsedExpr, ParseError> {
        let mut entries = Vec::new();
        if !self.check(&TokenKind::RightBrace) {
            loop {
                let key = self.parsed_expression()?;
                self.consume(&TokenKind::Colon, "典之键后须有冒号")?;
                let value = self.parsed_expression()?;
                entries.push((key, value));
                if !self.matches(&TokenKind::Comma) {
                    break;
                }
                if self.check(&TokenKind::RightBrace) {
                    break;
                }
            }
        }
        let close = self
            .consume(&TokenKind::RightBrace, "典末尾须有右花括号")?
            .span
            .clone();
        let depth = entries
            .iter()
            .flat_map(|(key, value)| [key.depth, value.depth])
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.parsed_expr(
            ExprKind::Map(
                entries
                    .into_iter()
                    .map(|(key, value)| (key.expr, value.expr))
                    .collect(),
            ),
            open.through(&close),
            depth,
        )
    }

    fn optional_type_ref(&mut self) -> Result<Option<TypeRef>, ParseError> {
        if !self.matches(&TokenKind::Colon) {
            return Ok(None);
        }
        let colon = self.previous().span.clone();
        let (kind, span) = self.type_union()?;
        Ok(Some(TypeRef::new(kind, colon.through(&span))))
    }

    fn type_union(&mut self) -> Result<(TypeKind, Span), ParseError> {
        self.with_type_depth(Self::type_union_inner)
    }

    fn type_union_inner(&mut self) -> Result<(TypeKind, Span), ParseError> {
        let (first, mut span) = self.type_primary()?;
        let mut variants = vec![first];
        while self.matches(&TokenKind::Pipe) {
            let (variant, variant_span) = self.type_primary().map_err(|mut error| {
                error.message = "联合类型的“|”之后须有完整类型".into();
                error
            })?;
            span = span.through(&variant_span);
            variants.push(variant);
        }
        if variants.len() == 1 {
            Ok((variants.pop().expect("one type variant"), span))
        } else {
            Ok((TypeKind::Union(variants), span))
        }
    }

    fn type_primary(&mut self) -> Result<(TypeKind, Span), ParseError> {
        let token = self.advance().clone();
        let (mut kind, mut span) = match token.kind {
            TokenKind::Identifier(name) => {
                let path = self.type_path_from_first(name, token.span.clone())?;
                if self.matches(&TokenKind::Less) {
                    let mut arguments = Vec::new();
                    loop {
                        arguments.push(self.type_union()?.0);
                        if !self.matches(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let close = self.consume_type_close_angle()?;
                    (
                        TypeKind::Generic {
                            base: path,
                            arguments,
                        },
                        token.span.through(&close),
                    )
                } else {
                    let span = path.span.clone();
                    (TypeKind::Named(path), span)
                }
            }
            TokenKind::Nil => (
                TypeKind::Named(TypePath::single("空", token.span.clone())),
                token.span,
            ),
            TokenKind::Class => (
                TypeKind::Named(TypePath::single("类", token.span.clone())),
                token.span,
            ),
            TokenKind::Enum => (
                TypeKind::Named(TypePath::single("枚", token.span.clone())),
                token.span,
            ),
            TokenKind::Function if self.matches(&TokenKind::LeftParen) => {
                let mut parameters = Vec::new();
                if !self.check(&TokenKind::RightParen) {
                    loop {
                        parameters.push(self.type_union()?.0);
                        if !self.matches(&TokenKind::Comma) {
                            break;
                        }
                    }
                }
                self.consume(&TokenKind::RightParen, "法类型参数末尾须有右括号")?;
                self.consume(&TokenKind::Colon, "法类型须以“：”注明归值")?;
                let (result, result_span) = self.type_union()?;
                (
                    TypeKind::Function {
                        parameters,
                        result: Box::new(result),
                    },
                    token.span.through(&result_span),
                )
            }
            TokenKind::Function => (
                TypeKind::Named(TypePath::single("法", token.span.clone())),
                token.span,
            ),
            _ => {
                return Err(ParseError {
                    message: "此处须有类型名、泛型类型或法类型".into(),
                    line: token.line,
                    column: token.column,
                    span: token.span,
                });
            }
        };
        if self.matches(&TokenKind::Question) {
            span = span.through(&self.previous().span);
            kind = TypeKind::Nullable(Box::new(kind));
        }
        Ok((kind, span))
    }

    fn consume_type_close_angle(&mut self) -> Result<Span, ParseError> {
        if self.matches(&TokenKind::Greater) {
            return Ok(self.previous().span.clone());
        }
        let next_kind = match self.peek().kind {
            TokenKind::GreaterGreater => Some(TokenKind::Greater),
            TokenKind::GreaterGreaterGreater => Some(TokenKind::GreaterGreater),
            _ => None,
        };
        if let Some(remainder_kind) = next_kind {
            let token = &mut self.tokens[self.current];
            let first_span = Span::new(
                token.span.source.clone(),
                token.span.line,
                token.span.column,
                token.span.line,
                token.span.column + 1,
            );
            let next_col = token.span.column + 1;
            token.kind = remainder_kind;
            token.column = next_col;
            token.span = Span::new(
                token.span.source.clone(),
                token.span.line,
                next_col,
                token.span.end_line,
                token.span.end_column,
            );
            return Ok(first_span);
        }
        Err(self.error_here("泛型类型末尾须有“>”"))
    }

    fn type_path(&mut self, message: &str) -> Result<TypePath, ParseError> {
        let (name, span) = self.identifier_token(message)?;
        self.type_path_from_first(name, span)
    }

    fn type_path_from_first(&mut self, name: String, span: Span) -> Result<TypePath, ParseError> {
        let mut segments = vec![TypePathSegment { name, span }];
        while self.matches(&TokenKind::Dot) {
            let (name, span) = self.identifier_token("类型路径的点号之后须有标识符")?;
            segments.push(TypePathSegment { name, span });
        }
        Ok(TypePath::new(segments))
    }

    fn end_statement(&mut self) -> Result<(), ParseError> {
        self.consume(&TokenKind::Semicolon, "语句末尾须有“；”")?;
        Ok(())
    }

    fn identifier_token(&mut self, message: &str) -> Result<(String, Span), ParseError> {
        let token = self.advance().clone();
        match token.kind {
            TokenKind::Identifier(name) => Ok((name, token.span)),
            _ => Err(ParseError {
                message: message.into(),
                line: token.line,
                column: token.column,
                span: token.span,
            }),
        }
    }

    fn consume(&mut self, kind: &TokenKind, message: &str) -> Result<&Token, ParseError> {
        if self.check(kind) {
            return Ok(self.advance());
        }
        Err(self.error_here(message))
    }

    fn matches(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind)
    }

    fn advance(&mut self) -> &Token {
        if !self.check(&TokenKind::Eof) {
            self.current += 1;
        }
        self.previous()
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.current]
    }

    fn peek_offset_kind(&self, offset: usize) -> Option<&TokenKind> {
        self.tokens
            .get(self.current + offset)
            .map(|token| &token.kind)
    }

    fn previous(&self) -> &Token {
        &self.tokens[self.current.saturating_sub(1)]
    }

    fn stmt(&self, start: Span, kind: StmtKind) -> Stmt {
        Stmt::new(kind, start.through(&self.previous().span))
    }

    fn with_statement_depth<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        if self.statement_depth >= MAX_SYNTAX_DEPTH {
            return Err(self.error_here(SYNTAX_DEPTH_ERROR));
        }
        self.statement_depth += 1;
        let result = parse(self);
        self.statement_depth -= 1;
        result
    }

    fn with_expression_depth<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        if self.expression_depth >= MAX_SYNTAX_DEPTH {
            return Err(self.error_here(SYNTAX_DEPTH_ERROR));
        }
        self.expression_depth += 1;
        let result = parse(self);
        self.expression_depth -= 1;
        result
    }

    fn with_type_depth<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        if self.type_depth >= MAX_SYNTAX_DEPTH {
            return Err(self.error_here(SYNTAX_DEPTH_ERROR));
        }
        self.type_depth += 1;
        let result = parse(self);
        self.type_depth -= 1;
        result
    }

    fn parsed_expr(
        &self,
        kind: ExprKind,
        span: Span,
        depth: usize,
    ) -> Result<ParsedExpr, ParseError> {
        if depth > MAX_SYNTAX_DEPTH {
            return Err(ParseError {
                message: SYNTAX_DEPTH_ERROR.into(),
                line: span.line,
                column: span.column,
                span,
            });
        }
        Ok(ParsedExpr {
            expr: Expr::new(kind, span),
            depth,
        })
    }

    fn parsed_chain_expr(
        &self,
        kind: ExprKind,
        span: Span,
        depth: usize,
    ) -> Result<ParsedExpr, ParseError> {
        if depth > MAX_CHAIN_DEPTH {
            return Err(ParseError {
                message: CHAIN_DEPTH_ERROR.into(),
                line: span.line,
                column: span.column,
                span,
            });
        }
        Ok(ParsedExpr {
            expr: Expr::new(kind, span),
            depth,
        })
    }

    fn error_here(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            line: self.peek().line,
            column: self.peek().column,
            span: self.peek().span.clone(),
        }
    }

    fn error_previous(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            line: self.previous().line,
            column: self.previous().column,
            span: self.previous().span.clone(),
        }
    }
}

fn is_int_min_magnitude_token(token: &Token) -> bool {
    if token.span.line != token.span.end_line {
        return false;
    }
    let Some(line) = token.span.source.line(token.span.line) else {
        return false;
    };
    let slice: String = line
        .chars()
        .skip(token.span.column.saturating_sub(1))
        .take(token.span.end_column.saturating_sub(token.span.column))
        .collect();
    if slice.is_empty() || slice.contains('.') {
        return false;
    }
    if slice.starts_with("0x")
        || slice.starts_with("0X")
        || slice.starts_with("0b")
        || slice.starts_with("0B")
        || slice.starts_with("0o")
        || slice.starts_with("0O")
    {
        return true;
    }
    !slice.contains('e') && !slice.contains('E')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer;

    #[test]
    fn parses_typed_function_and_call() {
        let tokens =
            lexer::scan("法 相加（甲：数，乙：数）：数 则 归 甲 加 乙；终 言 相加（2，3）；")
                .unwrap();
        let statements = parse(tokens).unwrap();
        assert_eq!(statements.len(), 2);
        assert!(
            matches!(&statements[0].kind, StmtKind::Function { name, params, .. } if name == "相加" && params.len() == 2)
        );
    }

    #[test]
    fn parses_async_functions_and_await_expressions() {
        let statements = crate::parse(
            "异 法 加一（值：数）：数 则 归 值 加 1；终 定 所得：数 为 候 加一（1）；",
        )
        .unwrap();
        assert!(matches!(
            &statements[0].kind,
            StmtKind::Function { is_async: true, .. }
        ));
        let StmtKind::Let { value, .. } = &statements[1].kind else {
            panic!("expected binding")
        };
        assert!(matches!(value.kind, ExprKind::Await { .. }));
    }

    #[test]
    fn parses_structured_generic_nullable_and_function_types() {
        let source = "法 应用（操作：法（数）：数，值：数?）：列<数|文> 则 归【操作（1）】；终";
        let statements = parse(lexer::scan(source).unwrap()).unwrap();
        let StmtKind::Function {
            params,
            return_type,
            ..
        } = &statements[0].kind
        else {
            panic!("expected function")
        };
        assert!(matches!(
            params[0].type_ref.as_ref().map(|ty| &ty.kind),
            Some(TypeKind::Function { .. })
        ));
        assert_eq!(params[1].type_ref.as_ref().unwrap().name, "数?");
        assert_eq!(return_type.as_ref().unwrap().name, "列<数|文>");
    }

    #[test]
    fn parses_class_members() {
        let tokens =
            lexer::scan("类 人 则 法 初始化（姓名：文）则 置 此.姓名 为 姓名；终 终").unwrap();
        let statements = parse(tokens).unwrap();
        assert!(
            matches!(&statements[0].kind, StmtKind::Class { name, methods, .. } if name == "人" && methods.len() == 1)
        );
    }

    #[test]
    fn parses_super_calls_and_type_tests() {
        let statements = parse(
            lexer::scan(
                "类 人 承 生灵 则 法 自述（）：文 则 令 值：数|文 为「」；若 值 是 文 则 归 父.自述（）；终 归「」；终 终",
            )
            .unwrap(),
        )
        .unwrap();
        let StmtKind::Class { methods, .. } = &statements[0].kind else {
            panic!("expected class");
        };
        let StmtKind::Function { body, .. } = &methods[0].kind else {
            panic!("expected method");
        };
        let StmtKind::If { condition, .. } = &body[1].kind else {
            panic!("expected if");
        };
        assert!(matches!(condition.kind, ExprKind::TypeTest { .. }));
    }

    #[test]
    fn parses_protocol_fields_visibility_and_static_methods() {
        let source = r#"
            协 可命名 则 域 姓名：文；法 显示（）：文；终
            类 用户 纳 可命名 则
                公 只 域 姓名：文；
                私 域 密语：文 为「无」；
                公 静 法 新建（姓名：文）：用户 则 归 用户（姓名）；终
                公 法 显示（）：文 则 归 此.姓名；终
            终
        "#;
        let statements = parse(lexer::scan(source).unwrap()).unwrap();
        assert!(
            matches!(&statements[0].kind, StmtKind::Protocol { fields, methods, .. } if fields.len() == 1 && methods.len() == 1)
        );
        assert!(
            matches!(&statements[1].kind, StmtKind::Class { protocols, fields, methods, .. } if protocols.len() == 1 && protocols[0].is_single("可命名") && fields.len() == 2 && methods[0].is_static)
        );
    }

    #[test]
    fn parses_qualified_types_in_every_recursive_position() {
        let source = r#"
            公 引「base.yx」为 基础；
            公 类 按钮 承 基础.视图 纳 基础.可描述，协议库.可点击 则
                公 域 内容：基础.视图?；
                公 法 转换（输入：列<基础.视图|基础.窗口>，操作：法（基础.视图，列<基础.按钮>）：基础.窗口）：任务<基础.视图> 则
                    若 此.内容 是 基础.按钮 则 归 操作（此.内容，输入）；终
                    归 此.内容；
                终
            终
        "#;
        let statements = parse(lexer::scan(source).unwrap()).unwrap();
        assert!(statements[0].public);
        assert!(matches!(statements[0].kind, StmtKind::Import { .. }));
        let StmtKind::Class {
            superclass,
            protocols,
            fields,
            methods,
            ..
        } = &statements[1].kind
        else {
            panic!("expected class")
        };
        assert_eq!(superclass.as_ref().unwrap().to_string(), "基础.视图");
        assert_eq!(superclass.as_ref().unwrap().segments.len(), 2);
        assert_eq!(protocols[0].to_string(), "基础.可描述");
        assert_eq!(protocols[1].to_string(), "协议库.可点击");
        assert_eq!(fields[0].type_ref.name, "基础.视图?");
        let StmtKind::Function {
            params,
            return_type,
            body,
            ..
        } = &methods[0].kind
        else {
            panic!("expected method")
        };
        assert_eq!(
            params[0].type_ref.as_ref().unwrap().name,
            "列<基础.视图|基础.窗口>"
        );
        assert_eq!(
            params[1].type_ref.as_ref().unwrap().name,
            "法（基础.视图，列<基础.按钮>）：基础.窗口"
        );
        assert_eq!(return_type.as_ref().unwrap().name, "任务<基础.视图>");
        let StmtKind::If { condition, .. } = &body[0].kind else {
            panic!("expected type-test branch")
        };
        let ExprKind::TypeTest { type_ref, .. } = &condition.kind else {
            panic!("expected type test")
        };
        assert_eq!(type_ref.name, "基础.按钮");
        assert_eq!(type_ref.span.source.name, "<文句>");
    }

    #[test]
    fn qualified_type_errors_point_at_the_broken_segment() {
        let error = parse(lexer::scan("定 根：基础. 为 空；").unwrap()).unwrap_err();
        assert_eq!(error.message, "类型路径的点号之后须有标识符");
        assert_eq!(error.span.column, 9);

        let error = parse(lexer::scan("类 按钮 承 基础. 则 终").unwrap()).unwrap_err();
        assert_eq!(error.message, "类型路径的点号之后须有标识符");
        assert_eq!(error.span.column, 12);
    }

    #[test]
    fn public_import_is_top_level_only() {
        let statements = parse(lexer::scan("公 引「views.yx」为 视图；").unwrap()).unwrap();
        assert!(statements[0].public);
        assert!(matches!(statements[0].kind, StmtKind::Import { .. }));

        let error =
            parse(lexer::scan("若 真 则 公 引「views.yx」为 视图；终").unwrap()).unwrap_err();
        assert_eq!(error.message, "“公 引”只可用于模块顶层");
        assert_eq!(error.span.column, 7);
    }

    #[test]
    fn parses_tuple_slice_and_try() {
        let source = "定 项目：元 为（1，2，3）；言 项目【1：】；试 则 言 项目；救 错 则 抛 错；终";
        let statements = parse(lexer::scan(source).unwrap()).unwrap();
        assert_eq!(statements.len(), 3);
        assert!(matches!(
            &statements[1].kind,
            StmtKind::Print(Expr {
                kind: ExprKind::Slice { .. },
                ..
            })
        ));
    }

    #[test]
    fn parse_errors_render_source_excerpt() {
        let error = parse(lexer::scan_named("言 1\n", "坏例.yx").unwrap()).unwrap_err();
        let rendered = error.to_string();
        assert!(rendered.contains("坏例.yx:2:1"));
        assert!(rendered.contains("语句末尾须有"));
    }

    #[test]
    fn accepts_syntax_at_the_depth_limit() {
        let list_depth = MAX_SYNTAX_DEPTH - 1;
        let sources = [
            format!("言 {}1{}；", "[".repeat(list_depth), "]".repeat(list_depth)),
            format!("言 {}1；", "-".repeat(MAX_SYNTAX_DEPTH - 1)),
            format!("言 {}1；", "1 加 ".repeat(MAX_SYNTAX_DEPTH - 1)),
            format!("言 值{}；", ".成员".repeat(MAX_SYNTAX_DEPTH - 1)),
            format!(
                "定 值：{}数{} 为 1；",
                "列<".repeat(MAX_SYNTAX_DEPTH - 1),
                ">".repeat(MAX_SYNTAX_DEPTH - 1)
            ),
            format!(
                "{}言 1；{}",
                "若 真 则 ".repeat(MAX_SYNTAX_DEPTH - 1),
                "终 ".repeat(MAX_SYNTAX_DEPTH - 1)
            ),
            format!(
                "{}言 {}1{}；{}",
                "若 真 则 ".repeat(MAX_SYNTAX_DEPTH - 1),
                "[".repeat(MAX_SYNTAX_DEPTH - 1),
                "]".repeat(MAX_SYNTAX_DEPTH - 1),
                "终 ".repeat(MAX_SYNTAX_DEPTH - 1)
            ),
        ];

        for source in sources {
            parse(lexer::scan(&source).unwrap()).unwrap();
            let statements = crate::parse(&source).unwrap();
            let formatted = crate::formatter::format(&statements);
            crate::parse(&formatted).unwrap();
        }
    }

    #[test]
    fn accepts_long_flat_binary_and_member_chains() {
        let binary_chain = format!("言 {}1；", "1 加 ".repeat(MAX_CHAIN_DEPTH - 1));
        let member_chain = format!("言 值{}；", ".成员".repeat(MAX_CHAIN_DEPTH - 1));
        parse(lexer::scan(&binary_chain).unwrap()).unwrap();
        parse(lexer::scan(&member_chain).unwrap()).unwrap();
    }

    #[test]
    fn rejects_every_unbounded_syntax_depth_path() {
        let syntax_sources = [
            "[".repeat(MAX_SYNTAX_DEPTH + 1),
            format!("言 {}1；", "-".repeat(MAX_SYNTAX_DEPTH)),
            format!(
                "定 值：{}数{} 为 1；",
                "列<".repeat(MAX_SYNTAX_DEPTH),
                ">".repeat(MAX_SYNTAX_DEPTH)
            ),
            format!(
                "{}言 1；{}",
                "若 真 则 ".repeat(MAX_SYNTAX_DEPTH),
                "终 ".repeat(MAX_SYNTAX_DEPTH)
            ),
        ];

        for source in syntax_sources {
            let error = parse(lexer::scan(&source).unwrap()).unwrap_err();
            assert_eq!(error.message, SYNTAX_DEPTH_ERROR, "source: {source}");
        }

        let chain_sources = [
            format!("言 {}1；", "1 加 ".repeat(MAX_CHAIN_DEPTH)),
            format!("言 值{}；", ".成员".repeat(MAX_CHAIN_DEPTH)),
        ];
        for source in chain_sources {
            let error = parse(lexer::scan(&source).unwrap()).unwrap_err();
            assert_eq!(error.message, CHAIN_DEPTH_ERROR, "source: {source}");
        }
    }
}
