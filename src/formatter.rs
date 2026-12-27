//! 言序源码格式化器。
//!
//! 保留源文件中的 `//` / `#` 注释与合理的逻辑空行，并按解析器运算符优先级
//! 仅在必要处保留全角括号。

use crate::ast::{
    EnumVariantDecl, Expr, ExprKind, FieldDecl, InterpolationPart, LambdaBody, Literal, MatchArm,
    MatchArmBody, Parameter, Pattern, PatternKind, Stmt, StmtKind, TypeParam, TypeRef, Visibility,
};
use crate::source::Span;
use crate::token::{Token, TokenKind};
use std::collections::BTreeSet;

/// 格式化已解析的语句切片。
///
/// 若语句携带真实的源文件 span，会自动从源文本中还原注释与空行；
/// 仅包含注释而无语句的文件请使用 [`format_source`] 或 [`format_source_named`]。
pub fn format(statements: &[Stmt]) -> String {
    let source = statements.first().and_then(|statement| {
        let file = &statement.span.source;
        if file.text.is_empty() || file.name == "<内部>" {
            None
        } else {
            Some(file.text.as_str())
        }
    });
    format_with_source(statements, source)
}

/// 解析并格式化源码字符串，完整保留所有 `//` 与 `#` 注释（含纯注释文件）及逻辑空行。
pub fn format_source(source: &str) -> Result<String, crate::YanxuError> {
    format_source_named(source, "<文句>")
}

/// 解析并格式化带文件名的源码字符串，完整保留所有注释及逻辑空行。
pub fn format_source_named(
    source: &str,
    name: impl Into<String>,
) -> Result<String, crate::YanxuError> {
    let statements = crate::parse_named(source, name)?;
    Ok(format_with_source(&statements, Some(source)))
}

fn format_with_source(statements: &[Stmt], source: Option<&str>) -> String {
    let trivia = source.map(SourceTrivia::scan);
    let mut formatter = Formatter {
        output: String::new(),
        trivia,
        comment_idx: 0,
        hoisted_comments: Vec::new(),
    };
    formatter.program(statements);
    #[cfg(debug_assertions)]
    if let Some(trivia) = &formatter.trivia {
        debug_assert_eq!(
            formatter.comment_idx,
            trivia.comments.len(),
            "格式化器不得丢弃任何源注释"
        );
    }
    formatter.output
}

#[derive(Debug, Clone)]
struct Comment {
    line: usize,
    column: usize,
    text: String,
    is_inline: bool,
}

impl Comment {
    fn pos(&self) -> (usize, usize) {
        (self.line, self.column)
    }
}

struct SourceTrivia {
    comments: Vec<Comment>,
    blank_lines: BTreeSet<usize>,
    tokens: Vec<Token>,
}

impl SourceTrivia {
    fn scan(source: &str) -> Self {
        let chars: Vec<char> = source.chars().collect();
        let mut idx = 0usize;
        let mut line = 1usize;
        let mut column = 1usize;
        let mut line_has_code = false;
        let mut line_has_non_ws = false;
        let mut comments = Vec::new();
        let mut blank_lines = BTreeSet::new();

        let advance = |idx: &mut usize, line: &mut usize, column: &mut usize| -> char {
            let ch = chars[*idx];
            *idx += 1;
            if ch == '\n' {
                *line += 1;
                *column = 1;
            } else {
                *column += 1;
            }
            ch
        };

        while idx < chars.len() {
            let ch = chars[idx];
            match ch {
                ' ' | '\t' | '\r' => {
                    advance(&mut idx, &mut line, &mut column);
                }
                '\n' => {
                    if !line_has_non_ws {
                        blank_lines.insert(line);
                    }
                    advance(&mut idx, &mut line, &mut column);
                    line_has_code = false;
                    line_has_non_ws = false;
                }
                '/' if chars.get(idx + 1) == Some(&'/') => {
                    let start_line = line;
                    let start_col = column;
                    let is_inline = line_has_code;
                    let mut raw = String::new();
                    while idx < chars.len() && chars[idx] != '\n' {
                        raw.push(advance(&mut idx, &mut line, &mut column));
                    }
                    let text = raw.trim_end_matches([' ', '\t', '\r']).to_owned();
                    comments.push(Comment {
                        line: start_line,
                        column: start_col,
                        text,
                        is_inline,
                    });
                    line_has_non_ws = true;
                }
                '#' => {
                    let start_line = line;
                    let start_col = column;
                    let is_inline = line_has_code;
                    let mut raw = String::new();
                    while idx < chars.len() && chars[idx] != '\n' {
                        raw.push(advance(&mut idx, &mut line, &mut column));
                    }
                    let text = raw.trim_end_matches([' ', '\t', '\r']).to_owned();
                    comments.push(Comment {
                        line: start_line,
                        column: start_col,
                        text,
                        is_inline,
                    });
                    line_has_non_ws = true;
                }
                '"' | '“' | '「' => {
                    let is_interp = idx > 0 && chars[idx - 1] == '插';
                    let closing = match ch {
                        '"' => '"',
                        '“' => '”',
                        _ => '」',
                    };
                    advance(&mut idx, &mut line, &mut column);
                    line_has_code = true;
                    line_has_non_ws = true;
                    let mut interp_depth = 0usize;
                    while idx < chars.len() {
                        let c = chars[idx];
                        if interp_depth == 0 && c == closing {
                            advance(&mut idx, &mut line, &mut column);
                            break;
                        }
                        if is_interp && c == '{' {
                            advance(&mut idx, &mut line, &mut column);
                            if interp_depth == 0 && chars.get(idx) == Some(&'{') {
                                advance(&mut idx, &mut line, &mut column);
                            } else {
                                interp_depth += 1;
                            }
                            continue;
                        }
                        if is_interp && c == '}' && interp_depth > 0 {
                            advance(&mut idx, &mut line, &mut column);
                            interp_depth -= 1;
                            continue;
                        }
                        if interp_depth > 0 && matches!(c, '"' | '“' | '「') {
                            let inner_closing = match c {
                                '"' => '"',
                                '“' => '”',
                                _ => '」',
                            };
                            advance(&mut idx, &mut line, &mut column);
                            while idx < chars.len() {
                                let ic = chars[idx];
                                if ic == inner_closing {
                                    advance(&mut idx, &mut line, &mut column);
                                    break;
                                }
                                if ic == '\\' {
                                    advance(&mut idx, &mut line, &mut column);
                                    if idx < chars.len() {
                                        advance(&mut idx, &mut line, &mut column);
                                    }
                                    continue;
                                }
                                advance(&mut idx, &mut line, &mut column);
                            }
                            continue;
                        }
                        if c == '\n' {
                            advance(&mut idx, &mut line, &mut column);
                            line_has_code = true;
                            line_has_non_ws = true;
                            continue;
                        }
                        if c == '\\' {
                            advance(&mut idx, &mut line, &mut column);
                            if idx < chars.len() {
                                let escaped = advance(&mut idx, &mut line, &mut column);
                                if escaped == '\n' {
                                    line_has_code = true;
                                    line_has_non_ws = true;
                                }
                            }
                            continue;
                        }
                        advance(&mut idx, &mut line, &mut column);
                    }
                }
                _ => {
                    advance(&mut idx, &mut line, &mut column);
                    line_has_code = true;
                    line_has_non_ws = true;
                }
            }
        }

        let tokens = crate::lexer::scan_named(source, "<format>").unwrap_or_default();
        Self {
            comments,
            blank_lines,
            tokens,
        }
    }

    fn has_blank_between(&self, prev_line: usize, next_line: usize) -> bool {
        if next_line <= prev_line + 1 {
            return false;
        }
        self.blank_lines
            .range((prev_line + 1)..next_line)
            .next()
            .is_some()
    }

    fn effective_start(&self, span: &Span) -> (usize, usize) {
        let target = span_start(span);
        let Ok(mut idx) = self
            .tokens
            .binary_search_by_key(&target, |token| span_start(&token.span))
        else {
            return target;
        };
        while idx > 0 {
            let prev = &self.tokens[idx - 1];
            if matches!(
                prev.kind,
                TokenKind::Public
                    | TokenKind::Private
                    | TokenKind::Readonly
                    | TokenKind::Static
                    | TokenKind::Async
            ) {
                idx -= 1;
            } else {
                break;
            }
        }
        span_start(&self.tokens[idx].span)
    }

    fn has_code_token_between(&self, after: (usize, usize), before: (usize, usize)) -> bool {
        if after >= before {
            return false;
        }
        let idx = self
            .tokens
            .partition_point(|token| span_start(&token.span) < after);
        self.tokens
            .get(idx)
            .is_some_and(|token| token.kind != TokenKind::Eof && span_start(&token.span) < before)
    }

    fn find_first_keyword(
        &self,
        from: (usize, usize),
        limit: (usize, usize),
        kind: &TokenKind,
    ) -> Option<&Span> {
        let idx = self
            .tokens
            .partition_point(|token| span_start(&token.span) < from);
        for token in &self.tokens[idx..] {
            if span_start(&token.span) >= limit || token.kind == TokenKind::Eof {
                break;
            }
            if std::mem::discriminant(&token.kind) == std::mem::discriminant(kind) {
                return Some(&token.span);
            }
        }
        None
    }

    fn find_closing_end(&self, stmt_span: &Span) -> Option<&Span> {
        let start = span_start(stmt_span);
        let end = span_end(stmt_span);
        let idx = self
            .tokens
            .partition_point(|token| span_start(&token.span) < start);
        let mut last_end = None;
        for token in &self.tokens[idx..] {
            if span_start(&token.span) >= end || token.kind == TokenKind::Eof {
                break;
            }
            if token.kind == TokenKind::End {
                last_end = Some(&token.span);
            }
        }
        last_end
    }

    fn find_block_divider(
        &self,
        after: (usize, usize),
        limit: (usize, usize),
        target: &TokenKind,
    ) -> Option<&Span> {
        let start_idx = self
            .tokens
            .partition_point(|token| span_start(&token.span) < after);
        let mut depth = 0usize;
        let mut idx = start_idx;
        while idx < self.tokens.len() {
            let token = &self.tokens[idx];
            if span_start(&token.span) >= limit || token.kind == TokenKind::Eof {
                break;
            }
            if depth == 0 && std::mem::discriminant(&token.kind) == std::mem::discriminant(target) {
                return Some(&token.span);
            }
            match token.kind {
                TokenKind::If
                | TokenKind::While
                | TokenKind::For
                | TokenKind::Try
                | TokenKind::Match
                | TokenKind::Class
                | TokenKind::Enum
                | TokenKind::Protocol => {
                    depth += 1;
                }
                TokenKind::Function => {
                    if self.function_token_has_body(idx, limit) {
                        depth += 1;
                    }
                }
                TokenKind::End => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
            idx += 1;
        }
        None
    }

    /// 判断 `TokenKind::Function` 是带 `则...终` 的函数体还是协中仅以 `；` 结束的签名，
    /// 或是类型注解里的函数类型 `法（...）：...`。
    fn function_token_has_body(&self, fn_idx: usize, limit: (usize, usize)) -> bool {
        // 函数类型注解总是直接接 `（`（无函数名），而函数声明接标识符（及可选泛型参数 `<...>`）再接 `（`。
        let Some(next) = self.tokens.get(fn_idx + 1) else {
            return false;
        };
        if !matches!(next.kind, TokenKind::Identifier(_)) {
            return false;
        }
        let mut idx = fn_idx + 2;
        if self
            .tokens
            .get(idx)
            .is_some_and(|t| t.kind == TokenKind::Less)
        {
            let mut angle_depth = 0usize;
            while idx < self.tokens.len() {
                let token = &self.tokens[idx];
                if span_start(&token.span) >= limit || token.kind == TokenKind::Eof {
                    return false;
                }
                match token.kind {
                    TokenKind::Less => angle_depth += 1,
                    TokenKind::Greater => {
                        angle_depth = angle_depth.saturating_sub(1);
                        if angle_depth == 0 {
                            idx += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                idx += 1;
            }
        }
        if self
            .tokens
            .get(idx)
            .is_none_or(|t| t.kind != TokenKind::LeftParen)
        {
            return false;
        }
        let mut paren_depth = 0usize;
        while idx < self.tokens.len() {
            let token = &self.tokens[idx];
            if span_start(&token.span) >= limit || token.kind == TokenKind::Eof {
                return false;
            }
            match token.kind {
                TokenKind::LeftParen => paren_depth += 1,
                TokenKind::RightParen => {
                    paren_depth = paren_depth.saturating_sub(1);
                    if paren_depth == 0 {
                        idx += 1;
                        break;
                    }
                }
                _ => {}
            }
            idx += 1;
        }
        let mut angle_depth = 0usize;
        let mut type_paren_depth = 0usize;
        while idx < self.tokens.len() {
            let token = &self.tokens[idx];
            if span_start(&token.span) >= limit || token.kind == TokenKind::Eof {
                return false;
            }
            match token.kind {
                TokenKind::Less => angle_depth += 1,
                TokenKind::Greater => angle_depth = angle_depth.saturating_sub(1),
                TokenKind::LeftParen => type_paren_depth += 1,
                TokenKind::RightParen => type_paren_depth = type_paren_depth.saturating_sub(1),
                TokenKind::Then if angle_depth == 0 && type_paren_depth == 0 => return true,
                TokenKind::Semicolon | TokenKind::End
                    if angle_depth == 0 && type_paren_depth == 0 =>
                {
                    return false;
                }
                _ => {}
            }
            idx += 1;
        }
        false
    }
}

fn span_start(span: &Span) -> (usize, usize) {
    (span.line, span.column)
}

fn span_end(span: &Span) -> (usize, usize) {
    (span.end_line, span.end_column)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Precedence {
    Lowest = 0,
    Or = 1,
    And = 2,
    Equality = 3,
    TypeTest = 4,
    Comparison = 5,
    BitOr = 6,
    BitXor = 7,
    BitAnd = 8,
    Shift = 9,
    Term = 10,
    Factor = 11,
    Unary = 12,
    Postfix = 13,
    Primary = 14,
}

fn binary_precedence(operator: &TokenKind) -> Precedence {
    match operator {
        TokenKind::Or => Precedence::Or,
        TokenKind::And => Precedence::And,
        TokenKind::EqualEqual | TokenKind::BangEqual => Precedence::Equality,
        TokenKind::Greater | TokenKind::GreaterEqual | TokenKind::Less | TokenKind::LessEqual => {
            Precedence::Comparison
        }
        TokenKind::Pipe => Precedence::BitOr,
        TokenKind::Caret => Precedence::BitXor,
        TokenKind::Ampersand => Precedence::BitAnd,
        TokenKind::LessLess | TokenKind::GreaterGreater | TokenKind::GreaterGreaterGreater => {
            Precedence::Shift
        }
        TokenKind::Plus | TokenKind::Minus => Precedence::Term,
        TokenKind::Star | TokenKind::Slash | TokenKind::FloorDiv | TokenKind::Percent => {
            Precedence::Factor
        }
        _ => Precedence::Lowest,
    }
}

fn expr_precedence(expression: &Expr) -> Precedence {
    match &expression.kind {
        ExprKind::Literal(_)
        | ExprKind::StringInterpolation(_)
        | ExprKind::Variable(_)
        | ExprKind::This
        | ExprKind::Super { .. }
        | ExprKind::List(_)
        | ExprKind::Tuple(_)
        | ExprKind::Map(_)
        | ExprKind::Match { .. } => Precedence::Primary,
        ExprKind::Lambda { body, .. } => match body {
            LambdaBody::Expr(_) => Precedence::Lowest,
            LambdaBody::Block(_) => Precedence::Primary,
        },
        ExprKind::Call { .. }
        | ExprKind::Get { .. }
        | ExprKind::Index { .. }
        | ExprKind::Slice { .. }
        | ExprKind::TypeApply { .. } => Precedence::Postfix,
        ExprKind::Unary { .. } | ExprKind::Await { .. } => Precedence::Unary,
        ExprKind::TypeTest { .. } => Precedence::TypeTest,
        ExprKind::Binary { operator, .. } => binary_precedence(operator),
    }
}

fn is_top_level_block_decl(statement: &Stmt) -> bool {
    matches!(
        statement.kind,
        StmtKind::Function { .. }
            | StmtKind::Class { .. }
            | StmtKind::Enum { .. }
            | StmtKind::Protocol { .. }
    )
}

enum ClassMember<'a> {
    Field(&'a FieldDecl),
    Variant(&'a EnumVariantDecl),
    Method(&'a Stmt),
}

impl ClassMember<'_> {
    fn span(&self) -> &Span {
        match self {
            Self::Field(field) => &field.span,
            Self::Variant(variant) => &variant.span,
            Self::Method(method) => &method.span,
        }
    }

    fn is_method(&self) -> bool {
        matches!(self, Self::Method(_))
    }
}

struct Formatter {
    output: String,
    trivia: Option<SourceTrivia>,
    comment_idx: usize,
    hoisted_comments: Vec<Comment>,
}

impl Formatter {
    fn program(&mut self, statements: &[Stmt]) {
        if statements.is_empty() {
            let mut prev_line = None;
            self.flush_remaining_comments(0, &mut prev_line);
            return;
        }
        let mut prev_line: Option<usize> = None;
        let mut prev_was_decl = false;
        let mut has_prev_stmt = false;
        for statement in statements {
            let start = self.effective_start(&statement.span);
            let cur_is_decl = is_top_level_block_decl(statement);
            let needs_auto_blank = if let Some(prev) = prev_line {
                has_prev_stmt
                    && (prev_was_decl || cur_is_decl)
                    && !self.has_blank_between(prev, start.0)
            } else {
                false
            };
            if self.trivia.is_none() && has_prev_stmt {
                self.output.push('\n');
            }
            if needs_auto_blank {
                self.output.push('\n');
                prev_line = None;
            }
            self.emit_leading_comments(start, 0, &mut prev_line);
            if let Some(prev) = prev_line
                && self.has_blank_between(prev, start.0)
            {
                self.output.push('\n');
            }
            self.statement(statement, 0);
            prev_line = Some(statement.span.end_line);
            prev_was_decl = cur_is_decl;
            has_prev_stmt = true;
        }
        self.flush_remaining_comments(0, &mut prev_line);
    }

    fn effective_start(&self, span: &Span) -> (usize, usize) {
        self.trivia
            .as_ref()
            .map_or_else(|| span_start(span), |trivia| trivia.effective_start(span))
    }

    fn has_blank_between(&self, prev_line: usize, next_line: usize) -> bool {
        self.trivia
            .as_ref()
            .is_some_and(|trivia| trivia.has_blank_between(prev_line, next_line))
    }

    fn next_comment(&self) -> Option<&Comment> {
        self.trivia
            .as_ref()
            .and_then(|trivia| trivia.comments.get(self.comment_idx))
    }

    fn emit_leading_comments(
        &mut self,
        before: (usize, usize),
        depth: usize,
        prev_line: &mut Option<usize>,
    ) {
        while let Some(comment) = self.next_comment().cloned() {
            if comment.pos() >= before {
                break;
            }
            self.comment_idx += 1;
            if let Some(prev) = *prev_line
                && self.has_blank_between(prev, comment.line)
            {
                self.output.push('\n');
            }
            self.indent(depth);
            self.output.push_str(&comment.text);
            self.output.push('\n');
            *prev_line = Some(comment.line);
        }
    }

    fn flush_remaining_comments(&mut self, depth: usize, prev_line: &mut Option<usize>) {
        while let Some(comment) = self.next_comment().cloned() {
            self.comment_idx += 1;
            if let Some(prev) = *prev_line
                && self.has_blank_between(prev, comment.line)
            {
                self.output.push('\n');
            }
            self.indent(depth);
            self.output.push_str(&comment.text);
            self.output.push('\n');
            *prev_line = Some(comment.line);
        }
    }

    fn hoist_comments_before(&mut self, limit: (usize, usize)) {
        while let Some(comment) = self.next_comment().cloned() {
            if comment.pos() >= limit {
                break;
            }
            self.comment_idx += 1;
            self.hoisted_comments.push(comment);
        }
    }

    fn emit_trailing_inline_comment_at(&mut self, end_pos: (usize, usize)) -> bool {
        let Some(trivia) = &self.trivia else {
            return false;
        };
        let Some(comment) = trivia.comments.get(self.comment_idx) else {
            return false;
        };
        if comment.line == end_pos.0
            && comment.is_inline
            && comment.column >= end_pos.1
            && !trivia.has_code_token_between(end_pos, comment.pos())
        {
            let text = comment.text.clone();
            self.comment_idx += 1;
            self.output.push(' ');
            self.output.push_str(&text);
            return true;
        }
        false
    }

    fn has_comments_inside(&self, start: (usize, usize), end: (usize, usize)) -> bool {
        let Some(trivia) = &self.trivia else {
            return false;
        };
        let mut idx = self.comment_idx;
        while let Some(comment) = trivia.comments.get(idx) {
            let pos = comment.pos();
            if pos >= end {
                return false;
            }
            if pos >= start {
                return true;
            }
            idx += 1;
        }
        false
    }

    fn finish_with_hoisted(&mut self, before_len: usize, depth: usize, hoist_mark: usize) {
        if self.hoisted_comments.len() <= hoist_mark {
            return;
        }
        let hoisted: Vec<Comment> = self.hoisted_comments.drain(hoist_mark..).collect();
        let mut prefix = String::new();
        for comment in hoisted {
            prefix.push_str(&"    ".repeat(depth));
            prefix.push_str(&comment.text);
            prefix.push('\n');
        }
        self.output.insert_str(before_len, &prefix);
    }

    fn statement(&mut self, statement: &Stmt, depth: usize) {
        let before_len = self.output.len();
        let hoist_mark = self.hoisted_comments.len();
        let stmt_end = span_end(&statement.span);
        match &statement.kind {
            StmtKind::Let {
                name,
                type_ref,
                value,
                mutable,
            } => {
                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.output.push_str(if *mutable { "令 " } else { "定 " });
                self.output.push_str(name);
                self.type_ref(type_ref.as_ref());
                self.output.push_str(" 为 ");
                self.expression(value, depth);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Destructure {
                pattern,
                value,
                mutable,
            } => {
                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.output.push_str(if *mutable { "令 " } else { "定 " });
                self.pattern(pattern);
                self.output.push_str(" 为 ");
                self.expression(value, depth);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Set { target, value } => {
                self.indent(depth);
                self.output.push_str("置 ");
                self.expression(target, depth);
                self.output.push_str(" 为 ");
                self.expression(value, depth);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::CompoundSet {
                target,
                operator,
                value,
            } => {
                self.indent(depth);
                self.expression(target, depth);
                self.output.push(' ');
                self.output.push_str(compound_operator_text(operator));
                self.output.push(' ');
                self.expression(value, depth);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Break => {
                self.indent(depth);
                self.output.push_str("跳出；");
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Continue => {
                self.indent(depth);
                self.output.push_str("继续；");
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Print(expression) => {
                self.indent(depth);
                self.output.push_str("言 ");
                self.expression(expression, depth);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Expression(expression) => {
                self.indent(depth);
                self.expression(expression, depth);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Import { path, alias } => {
                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.output.push_str("引「");
                self.output.push_str(&escape(path));
                self.output.push_str("」为 ");
                self.output.push_str(alias);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::ImportMembers { path, members } => {
                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.output.push_str("引「");
                self.output.push_str(&escape(path));
                self.output.push_str("」取 ");
                for (index, member) in members.iter().enumerate() {
                    if index > 0 {
                        self.output.push('，');
                    }
                    self.output.push_str(&member.name);
                    if member.alias != member.name {
                        self.output.push_str(" 为 ");
                        self.output.push_str(&member.alias);
                    }
                }
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Throw(expression) => {
                self.indent(depth);
                self.output.push_str("抛 ");
                self.expression(expression, depth);
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::Return(expression) => {
                self.indent(depth);
                self.output.push('归');
                if let Some(expression) = expression {
                    self.output.push(' ');
                    self.expression(expression, depth);
                }
                self.output.push('；');
                self.hoist_comments_before(stmt_end);
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);
            }
            StmtKind::If {
                condition,
                then_branch,
                else_if_branches,
                else_branch,
            } => {
                let then_span = self.trivia.as_ref().and_then(|trivia| {
                    trivia
                        .find_first_keyword(span_end(&condition.span), stmt_end, &TokenKind::Then)
                        .cloned()
                });
                let end_span = self
                    .trivia
                    .as_ref()
                    .and_then(|trivia| trivia.find_closing_end(&statement.span).cloned());

                let mut elif_spans: Vec<(Option<Span>, Option<Span>)> =
                    Vec::with_capacity(else_if_branches.len());
                let mut search_after = then_span.as_ref().map(span_end);
                for (elif_cond, _) in else_if_branches {
                    let kw_span = match (&self.trivia, search_after, &end_span) {
                        (Some(trivia), Some(after), Some(end_span)) => trivia
                            .find_block_divider(after, span_start(end_span), &TokenKind::ElseIf)
                            .cloned(),
                        _ => None,
                    };
                    let elif_then_span = match (&self.trivia, &end_span) {
                        (Some(trivia), Some(end_span)) => trivia
                            .find_first_keyword(
                                span_end(&elif_cond.span),
                                span_start(end_span),
                                &TokenKind::Then,
                            )
                            .cloned(),
                        _ => None,
                    };
                    if let Some(ts) = &elif_then_span {
                        search_after = Some(span_end(ts));
                    }
                    elif_spans.push((kw_span, elif_then_span));
                }

                let else_span = match (&self.trivia, search_after, &end_span) {
                    (Some(trivia), Some(after), Some(end_span)) => trivia
                        .find_block_divider(after, span_start(end_span), &TokenKind::Else)
                        .cloned(),
                    _ => None,
                };

                self.indent(depth);
                self.output.push_str("若 ");
                self.expression(condition, depth);
                self.output.push_str(" 则");
                if let Some(then_span) = &then_span {
                    self.hoist_comments_before(span_end(then_span));
                    self.emit_trailing_inline_comment_at(span_end(then_span));
                }
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);

                let then_limit = elif_spans
                    .first()
                    .and_then(|(kw, _)| kw.as_ref())
                    .map(span_start)
                    .or_else(|| else_span.as_ref().map(span_start))
                    .or_else(|| end_span.as_ref().map(span_start));
                self.block(then_branch, depth + 1, then_limit);

                for (idx, (elif_cond, elif_body)) in else_if_branches.iter().enumerate() {
                    let elif_before_len = self.output.len();
                    let elif_hoist_mark = self.hoisted_comments.len();
                    self.indent(depth);
                    self.output.push_str("否则若 ");
                    self.expression(elif_cond, depth);
                    self.output.push_str(" 则");
                    if let Some((_, Some(elif_then_span))) = elif_spans.get(idx) {
                        self.hoist_comments_before(span_end(elif_then_span));
                        self.emit_trailing_inline_comment_at(span_end(elif_then_span));
                    }
                    self.output.push('\n');
                    self.finish_with_hoisted(elif_before_len, depth, elif_hoist_mark);

                    let body_limit = elif_spans
                        .get(idx + 1)
                        .and_then(|(kw, _)| kw.as_ref())
                        .map(span_start)
                        .or_else(|| else_span.as_ref().map(span_start))
                        .or_else(|| end_span.as_ref().map(span_start));
                    self.block(elif_body, depth + 1, body_limit);
                }

                if !else_branch.is_empty() {
                    self.indent(depth);
                    self.output.push_str("否则");
                    if let Some(else_span) = &else_span {
                        self.emit_trailing_inline_comment_at(span_end(else_span));
                    }
                    self.output.push('\n');
                    self.block(else_branch, depth + 1, end_span.as_ref().map(span_start));
                } else if let Some(end_span) = &end_span {
                    // 源码里有空 `否则` 且带注释时，仍将其中注释安全保留在块末尾。
                    let mut prev_line = None;
                    self.emit_leading_comments(span_start(end_span), depth + 1, &mut prev_line);
                }

                self.indent(depth);
                self.output.push('终');
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
            }
            StmtKind::While { condition, body } => {
                let then_span = self.trivia.as_ref().and_then(|trivia| {
                    trivia
                        .find_first_keyword(span_end(&condition.span), stmt_end, &TokenKind::Then)
                        .cloned()
                });
                let end_span = self
                    .trivia
                    .as_ref()
                    .and_then(|trivia| trivia.find_closing_end(&statement.span).cloned());

                self.indent(depth);
                self.output.push_str("当 ");
                self.expression(condition, depth);
                self.output.push_str(" 则");
                if let Some(then_span) = &then_span {
                    self.hoist_comments_before(span_end(then_span));
                    self.emit_trailing_inline_comment_at(span_end(then_span));
                }
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);

                self.block(body, depth + 1, end_span.as_ref().map(span_start));

                self.indent(depth);
                self.output.push('终');
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
            }
            StmtKind::For {
                name,
                type_ref,
                iterable,
                body,
            } => {
                let then_span = self.trivia.as_ref().and_then(|trivia| {
                    trivia
                        .find_first_keyword(span_end(&iterable.span), stmt_end, &TokenKind::Then)
                        .cloned()
                });
                let end_span = self
                    .trivia
                    .as_ref()
                    .and_then(|trivia| trivia.find_closing_end(&statement.span).cloned());

                self.indent(depth);
                self.output.push_str("逐 ");
                self.output.push_str(name);
                self.type_ref(type_ref.as_ref());
                self.output.push_str(" 于 ");
                self.expression(iterable, depth);
                self.output.push_str(" 则");
                if let Some(then_span) = &then_span {
                    self.hoist_comments_before(span_end(then_span));
                    self.emit_trailing_inline_comment_at(span_end(then_span));
                }
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);

                self.block(body, depth + 1, end_span.as_ref().map(span_start));

                self.indent(depth);
                self.output.push('终');
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
            }
            StmtKind::Match { subject, arms } => {
                self.indent(depth);
                self.format_match(
                    subject,
                    arms,
                    &statement.span,
                    depth,
                    before_len,
                    hoist_mark,
                );
                self.output.push('\n');
            }
            StmtKind::Function {
                name,
                type_params,
                params,
                return_type,
                body,
                is_async,
            } => {
                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.function_parts(
                    &statement.span,
                    name,
                    type_params,
                    params,
                    return_type.as_ref(),
                    body,
                    *is_async,
                    depth,
                    before_len,
                    hoist_mark,
                );
            }
            StmtKind::Class {
                name,
                type_params,
                superclass,
                superclass_args,
                protocols,
                protocol_args,
                fields,
                methods,
            } => {
                let header_after = protocol_args
                    .last()
                    .and_then(|args| args.last())
                    .map(|ty| span_end(&ty.span))
                    .or_else(|| protocols.last().map(|path| span_end(&path.span)))
                    .or_else(|| superclass_args.last().map(|ty| span_end(&ty.span)))
                    .or_else(|| superclass.as_ref().map(|path| span_end(&path.span)))
                    .or_else(|| type_params.last().map(|tp| span_end(&tp.span)))
                    .unwrap_or_else(|| span_start(&statement.span));
                let then_span = self.trivia.as_ref().and_then(|trivia| {
                    trivia
                        .find_first_keyword(header_after, stmt_end, &TokenKind::Then)
                        .cloned()
                });
                let end_span = self
                    .trivia
                    .as_ref()
                    .and_then(|trivia| trivia.find_closing_end(&statement.span).cloned());

                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.output.push_str("类 ");
                self.output.push_str(name);
                self.type_params(type_params);
                if let Some(superclass) = superclass {
                    self.output.push_str(" 承 ");
                    self.output.push_str(&superclass.to_string());
                    self.type_args(superclass_args);
                }
                if !protocols.is_empty() {
                    self.output.push_str(" 纳 ");
                    for (idx, protocol) in protocols.iter().enumerate() {
                        if idx > 0 {
                            self.output.push('，');
                        }
                        self.output.push_str(&protocol.to_string());
                        if let Some(args) = protocol_args.get(idx) {
                            self.type_args(args);
                        }
                    }
                }
                self.output.push_str(" 则");
                if let Some(then_span) = &then_span {
                    self.hoist_comments_before(span_end(then_span));
                    self.emit_trailing_inline_comment_at(span_end(then_span));
                }
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);

                let mut members: Vec<ClassMember<'_>> = fields
                    .iter()
                    .map(ClassMember::Field)
                    .chain(methods.iter().map(ClassMember::Method))
                    .collect();
                if self.trivia.is_some() {
                    members.sort_by_key(|member| self.effective_start(member.span()));
                }
                self.class_members(
                    &members,
                    depth + 1,
                    end_span.as_ref().map(span_start),
                    false,
                );

                self.indent(depth);
                self.output.push('终');
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
            }
            StmtKind::Enum {
                name,
                type_params,
                variants,
                methods,
            } => {
                let header_after = type_params
                    .last()
                    .map(|tp| span_end(&tp.span))
                    .unwrap_or_else(|| span_start(&statement.span));
                let then_span = self.trivia.as_ref().and_then(|trivia| {
                    trivia
                        .find_first_keyword(header_after, stmt_end, &TokenKind::Then)
                        .cloned()
                });
                let end_span = self
                    .trivia
                    .as_ref()
                    .and_then(|trivia| trivia.find_closing_end(&statement.span).cloned());

                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.output.push_str("枚 ");
                self.output.push_str(name);
                self.type_params(type_params);
                self.output.push_str(" 则");
                if let Some(then_span) = &then_span {
                    self.hoist_comments_before(span_end(then_span));
                    self.emit_trailing_inline_comment_at(span_end(then_span));
                }
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);

                let mut members: Vec<ClassMember<'_>> = variants
                    .iter()
                    .map(ClassMember::Variant)
                    .chain(methods.iter().map(ClassMember::Method))
                    .collect();
                if self.trivia.is_some() {
                    members.sort_by_key(|member| self.effective_start(member.span()));
                }
                self.class_members(
                    &members,
                    depth + 1,
                    end_span.as_ref().map(span_start),
                    false,
                );

                self.indent(depth);
                self.output.push('终');
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
            }
            StmtKind::Protocol {
                name,
                type_params,
                fields,
                methods,
            } => {
                let header_after = type_params
                    .last()
                    .map(|tp| span_end(&tp.span))
                    .unwrap_or_else(|| span_start(&statement.span));
                let then_span = self.trivia.as_ref().and_then(|trivia| {
                    trivia
                        .find_first_keyword(header_after, stmt_end, &TokenKind::Then)
                        .cloned()
                });
                let end_span = self
                    .trivia
                    .as_ref()
                    .and_then(|trivia| trivia.find_closing_end(&statement.span).cloned());

                self.indent(depth);
                if statement.public {
                    self.output.push_str("公 ");
                }
                self.output.push_str("协 ");
                self.output.push_str(name);
                self.type_params(type_params);
                self.output.push_str(" 则");
                if let Some(then_span) = &then_span {
                    self.hoist_comments_before(span_end(then_span));
                    self.emit_trailing_inline_comment_at(span_end(then_span));
                }
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);

                let mut members: Vec<ClassMember<'_>> = fields
                    .iter()
                    .map(ClassMember::Field)
                    .chain(methods.iter().map(ClassMember::Method))
                    .collect();
                if self.trivia.is_some() {
                    members.sort_by_key(|member| self.effective_start(member.span()));
                }
                self.class_members(&members, depth + 1, end_span.as_ref().map(span_start), true);

                self.indent(depth);
                self.output.push('终');
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
            }
            StmtKind::Try {
                try_branch,
                error_name,
                catch_branch,
                finally_branch,
            } => {
                let try_then_span = self.trivia.as_ref().and_then(|trivia| {
                    trivia
                        .find_first_keyword(span_start(&statement.span), stmt_end, &TokenKind::Then)
                        .cloned()
                });
                let end_span = self
                    .trivia
                    .as_ref()
                    .and_then(|trivia| trivia.find_closing_end(&statement.span).cloned());
                let catch_span = match (&self.trivia, &try_then_span, &end_span) {
                    (Some(trivia), Some(try_then_span), Some(end_span)) => trivia
                        .find_block_divider(
                            span_end(try_then_span),
                            span_start(end_span),
                            &TokenKind::Catch,
                        )
                        .cloned(),
                    _ => None,
                };
                let catch_then_span = match (&self.trivia, &catch_span, &end_span) {
                    (Some(trivia), Some(catch_span), Some(end_span)) => trivia
                        .find_first_keyword(
                            span_end(catch_span),
                            span_start(end_span),
                            &TokenKind::Then,
                        )
                        .cloned(),
                    _ => None,
                };
                let finally_search_after = catch_then_span
                    .as_ref()
                    .map(span_end)
                    .or_else(|| try_then_span.as_ref().map(span_end));
                let finally_span = match (&self.trivia, finally_search_after, &end_span) {
                    (Some(trivia), Some(after), Some(end_span)) => trivia
                        .find_block_divider(after, span_start(end_span), &TokenKind::Finally)
                        .cloned(),
                    _ => None,
                };
                let finally_then_span = match (&self.trivia, &finally_span, &end_span) {
                    (Some(trivia), Some(finally_span), Some(end_span)) => trivia
                        .find_first_keyword(
                            span_end(finally_span),
                            span_start(end_span),
                            &TokenKind::Then,
                        )
                        .cloned(),
                    _ => None,
                };

                self.indent(depth);
                self.output.push_str("试 则");
                if let Some(try_then_span) = &try_then_span {
                    self.hoist_comments_before(span_end(try_then_span));
                    self.emit_trailing_inline_comment_at(span_end(try_then_span));
                }
                self.output.push('\n');
                self.finish_with_hoisted(before_len, depth, hoist_mark);

                let try_limit = catch_span
                    .as_ref()
                    .map(span_start)
                    .or_else(|| finally_span.as_ref().map(span_start))
                    .or_else(|| end_span.as_ref().map(span_start));
                self.block(try_branch, depth + 1, try_limit);

                if let Some(error_name) = error_name {
                    let catch_before_len = self.output.len();
                    let catch_hoist_mark = self.hoisted_comments.len();
                    self.indent(depth);
                    self.output.push_str("救 ");
                    self.output.push_str(error_name);
                    self.output.push_str(" 则");
                    if let Some(catch_then_span) = &catch_then_span {
                        self.hoist_comments_before(span_end(catch_then_span));
                        self.emit_trailing_inline_comment_at(span_end(catch_then_span));
                    }
                    self.output.push('\n');
                    self.finish_with_hoisted(catch_before_len, depth, catch_hoist_mark);

                    let catch_limit = finally_span
                        .as_ref()
                        .map(span_start)
                        .or_else(|| end_span.as_ref().map(span_start));
                    self.block(catch_branch, depth + 1, catch_limit);
                }

                if let Some(finally_branch) = finally_branch {
                    let fin_before_len = self.output.len();
                    let fin_hoist_mark = self.hoisted_comments.len();
                    self.indent(depth);
                    self.output.push_str("终了 则");
                    if let Some(finally_then_span) = &finally_then_span {
                        self.hoist_comments_before(span_end(finally_then_span));
                        self.emit_trailing_inline_comment_at(span_end(finally_then_span));
                    }
                    self.output.push('\n');
                    self.finish_with_hoisted(fin_before_len, depth, fin_hoist_mark);

                    self.block(finally_branch, depth + 1, end_span.as_ref().map(span_start));
                }

                self.indent(depth);
                self.output.push('终');
                self.emit_trailing_inline_comment_at(stmt_end);
                self.output.push('\n');
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn function_parts(
        &mut self,
        stmt_span: &Span,
        name: &str,
        type_params: &[TypeParam],
        params: &[Parameter],
        return_type: Option<&TypeRef>,
        body: &[Stmt],
        is_async: bool,
        depth: usize,
        before_len: usize,
        hoist_mark: usize,
    ) {
        let stmt_end = span_end(stmt_span);
        let header_after = return_type
            .map(|ty| span_end(&ty.span))
            .or_else(|| params.last().map(|param| span_end(&param.span)))
            .or_else(|| type_params.last().map(|tp| span_end(&tp.span)))
            .unwrap_or_else(|| span_start(stmt_span));
        let then_span = self.trivia.as_ref().and_then(|trivia| {
            trivia
                .find_first_keyword(header_after, stmt_end, &TokenKind::Then)
                .cloned()
        });
        let end_span = self
            .trivia
            .as_ref()
            .and_then(|trivia| trivia.find_closing_end(stmt_span).cloned());

        if is_async {
            self.output.push_str("异 ");
        }
        self.output.push_str("法 ");
        self.output.push_str(name);
        self.type_params(type_params);
        self.parameters(params, depth);
        self.type_ref(return_type);
        self.output.push_str(" 则");
        if let Some(then_span) = &then_span {
            self.hoist_comments_before(span_end(then_span));
            self.emit_trailing_inline_comment_at(span_end(then_span));
        }
        self.output.push('\n');
        self.finish_with_hoisted(before_len, depth, hoist_mark);

        self.block(body, depth + 1, end_span.as_ref().map(span_start));

        self.indent(depth);
        self.output.push('终');
        self.emit_trailing_inline_comment_at(stmt_end);
        self.output.push('\n');
    }

    fn type_params(&mut self, type_params: &[TypeParam]) {
        if type_params.is_empty() {
            return;
        }
        self.output.push('<');
        for (idx, param) in type_params.iter().enumerate() {
            if idx > 0 {
                self.output.push('，');
            }
            self.output.push_str(&param.name);
            if !param.bounds.is_empty() {
                self.output.push('：');
                for (bidx, bound) in param.bounds.iter().enumerate() {
                    if bidx > 0 {
                        self.output.push_str(" + ");
                    }
                    self.output.push_str(&bound.to_string());
                }
            }
        }
        self.output.push('>');
    }

    fn type_args(&mut self, type_args: &[TypeRef]) {
        if type_args.is_empty() {
            return;
        }
        self.output.push('<');
        for (idx, arg) in type_args.iter().enumerate() {
            if idx > 0 {
                self.output.push('，');
            }
            self.output.push_str(&arg.name);
        }
        self.output.push('>');
    }

    fn enum_variant(&mut self, variant: &EnumVariantDecl, depth: usize) {
        let before_len = self.output.len();
        let hoist_mark = self.hoisted_comments.len();
        let variant_end = span_end(&variant.span);
        self.indent(depth);
        self.output.push_str(&variant.name);
        if !variant.fields.is_empty() {
            self.output.push('（');
            for (idx, field) in variant.fields.iter().enumerate() {
                if idx > 0 {
                    self.output.push('，');
                }
                if let Some(fname) = &field.name {
                    self.output.push_str(fname);
                    self.output.push('：');
                }
                self.output.push_str(&field.type_ref.name);
            }
            self.output.push('）');
        }
        self.output.push('；');
        self.hoist_comments_before(variant_end);
        self.emit_trailing_inline_comment_at(variant_end);
        self.output.push('\n');
        self.finish_with_hoisted(before_len, depth, hoist_mark);
    }

    fn format_match(
        &mut self,
        subject: &Expr,
        arms: &[MatchArm],
        match_span: &Span,
        depth: usize,
        before_len: usize,
        hoist_mark: usize,
    ) {
        self.format_match_inner(
            subject, arms, match_span, depth, true, before_len, hoist_mark,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn format_match_inner(
        &mut self,
        subject: &Expr,
        arms: &[MatchArm],
        match_span: &Span,
        depth: usize,
        is_stmt: bool,
        before_len: usize,
        hoist_mark: usize,
    ) {
        let match_end = span_end(match_span);
        let then_span = self.trivia.as_ref().and_then(|trivia| {
            trivia
                .find_first_keyword(span_end(&subject.span), match_end, &TokenKind::Then)
                .cloned()
        });
        let end_span = self
            .trivia
            .as_ref()
            .and_then(|trivia| trivia.find_closing_end(match_span).cloned());

        self.output.push_str("匹 ");
        self.expression(subject, depth);
        self.output.push_str(" 则");
        if let Some(then_span) = &then_span {
            self.hoist_comments_before(span_end(then_span));
            self.emit_trailing_inline_comment_at(span_end(then_span));
        }
        self.output.push('\n');
        if is_stmt {
            self.finish_with_hoisted(before_len, depth, hoist_mark);
        }

        let mut prev_line: Option<usize> = None;
        for arm in arms {
            let arm_start = span_start(&arm.span);
            let arm_end = span_end(&arm.span);
            self.emit_leading_comments(arm_start, depth + 1, &mut prev_line);
            if let Some(prev) = prev_line
                && self.has_blank_between(prev, arm_start.0)
            {
                self.output.push('\n');
            }
            let arm_before = self.output.len();
            let arm_hoist = self.hoisted_comments.len();
            self.indent(depth + 1);
            self.output.push_str("案 ");
            self.pattern(&arm.pattern);
            if let Some(guard) = &arm.guard {
                self.output.push_str(" 若 ");
                self.expression(guard, depth + 1);
            }
            match &arm.body {
                MatchArmBody::Expr(expr) => {
                    self.output.push_str(" => ");
                    self.expression(expr, depth + 1);
                    self.output.push('；');
                    self.hoist_comments_before(arm_end);
                    self.emit_trailing_inline_comment_at(arm_end);
                    self.output.push('\n');
                    self.finish_with_hoisted(arm_before, depth + 1, arm_hoist);
                }
                MatchArmBody::Stmt(stmt) => {
                    self.output.push_str(" => ");
                    let stmt_insert_pos = self.output.len();
                    self.statement(stmt, depth + 1);
                    let leading_indent = "    ".repeat(depth + 1);
                    if self.output[stmt_insert_pos..].starts_with(&leading_indent) {
                        self.output.replace_range(
                            stmt_insert_pos..stmt_insert_pos + leading_indent.len(),
                            "",
                        );
                    }
                    self.finish_with_hoisted(arm_before, depth + 1, arm_hoist);
                }
                MatchArmBody::Block(stmts) => {
                    let body_after = arm
                        .guard
                        .as_ref()
                        .map(|g| span_end(&g.span))
                        .unwrap_or_else(|| span_end(&arm.pattern.span));
                    let arm_then = self.trivia.as_ref().and_then(|trivia| {
                        trivia
                            .find_first_keyword(body_after, arm_end, &TokenKind::Then)
                            .cloned()
                    });
                    let arm_close = self
                        .trivia
                        .as_ref()
                        .and_then(|trivia| trivia.find_closing_end(&arm.span).cloned());
                    self.output.push_str(" 则");
                    if let Some(arm_then) = &arm_then {
                        self.hoist_comments_before(span_end(arm_then));
                        self.emit_trailing_inline_comment_at(span_end(arm_then));
                    }
                    self.output.push('\n');
                    self.finish_with_hoisted(arm_before, depth + 1, arm_hoist);
                    self.block(stmts, depth + 2, arm_close.as_ref().map(span_start));
                    self.indent(depth + 1);
                    self.output.push('终');
                    self.emit_trailing_inline_comment_at(arm_end);
                    self.output.push('\n');
                }
            }
            prev_line = Some(arm.span.end_line);
        }
        if let Some(end_span) = &end_span {
            self.emit_leading_comments(span_start(end_span), depth + 1, &mut prev_line);
        }
        self.indent(depth);
        self.output.push('终');
        if is_stmt {
            self.emit_trailing_inline_comment_at(match_end);
        }
    }

    fn literal(&mut self, literal: &Literal) {
        match literal {
            Literal::Int(number) => self.output.push_str(&number.to_string()),
            Literal::Number(number) if number.fract() == 0.0 => {
                self.output.push_str(&format!("{number:.1}"));
            }
            Literal::Number(number) => self.output.push_str(&number.to_string()),
            Literal::String(text) => {
                self.output.push('「');
                self.output.push_str(&escape(text));
                self.output.push('」');
            }
            Literal::Bool(true) => self.output.push('真'),
            Literal::Bool(false) => self.output.push('假'),
            Literal::Nil => self.output.push('空'),
        }
    }

    fn block(&mut self, statements: &[Stmt], depth: usize, end_limit: Option<(usize, usize)>) {
        let mut prev_line: Option<usize> = None;
        for statement in statements {
            let start = self.effective_start(&statement.span);
            self.emit_leading_comments(start, depth, &mut prev_line);
            if let Some(prev) = prev_line
                && self.has_blank_between(prev, start.0)
            {
                self.output.push('\n');
            }
            self.statement(statement, depth);
            prev_line = Some(statement.span.end_line);
        }
        if let Some(limit) = end_limit {
            self.emit_leading_comments(limit, depth, &mut prev_line);
        }
    }

    fn class_members(
        &mut self,
        members: &[ClassMember<'_>],
        depth: usize,
        end_limit: Option<(usize, usize)>,
        is_protocol: bool,
    ) {
        let mut prev_line: Option<usize> = None;
        let mut prev_was_method = false;
        let mut has_prev = false;
        for member in members {
            let start = self.effective_start(member.span());
            let cur_is_method = !is_protocol && member.is_method();
            let needs_auto_blank = if let Some(prev) = prev_line {
                has_prev
                    && (prev_was_method || cur_is_method)
                    && !self.has_blank_between(prev, start.0)
            } else {
                false
            };
            if needs_auto_blank {
                self.output.push('\n');
                prev_line = None;
            }
            self.emit_leading_comments(start, depth, &mut prev_line);
            if let Some(prev) = prev_line
                && self.has_blank_between(prev, start.0)
            {
                self.output.push('\n');
            }
            match member {
                ClassMember::Field(field) => self.field(field, depth),
                ClassMember::Variant(variant) => self.enum_variant(variant, depth),
                ClassMember::Method(method) if is_protocol => self.protocol_method(method, depth),
                ClassMember::Method(method) => self.class_method(method, depth),
            }
            prev_line = Some(member.span().end_line);
            prev_was_method = cur_is_method;
            has_prev = true;
        }
        if let Some(limit) = end_limit {
            self.emit_leading_comments(limit, depth, &mut prev_line);
        }
    }

    fn field(&mut self, field: &FieldDecl, depth: usize) {
        let before_len = self.output.len();
        let hoist_mark = self.hoisted_comments.len();
        let field_end = span_end(&field.span);
        self.indent(depth);
        if field.visibility == Visibility::Private {
            self.output.push_str("私 ");
        } else {
            self.output.push_str("公 ");
        }
        if field.readonly {
            self.output.push_str("只 ");
        }
        if field.is_static {
            self.output.push_str("静 ");
        }
        self.output.push_str("域 ");
        self.output.push_str(&field.name);
        self.type_ref(Some(&field.type_ref));
        if let Some(initial) = &field.initial {
            self.output.push_str(" 为 ");
            self.expression(initial, depth);
        }
        self.output.push('；');
        self.hoist_comments_before(field_end);
        self.emit_trailing_inline_comment_at(field_end);
        self.output.push('\n');
        self.finish_with_hoisted(before_len, depth, hoist_mark);
    }

    fn class_method(&mut self, method: &Stmt, depth: usize) {
        let before_len = self.output.len();
        let hoist_mark = self.hoisted_comments.len();
        self.indent(depth);
        if method.member_visibility == Visibility::Private {
            self.output.push_str("私 ");
        } else {
            self.output.push_str("公 ");
        }
        if method.is_static {
            self.output.push_str("静 ");
        }
        let StmtKind::Function {
            name,
            type_params,
            params,
            return_type,
            body,
            is_async,
        } = &method.kind
        else {
            return;
        };
        self.function_parts(
            &method.span,
            name,
            type_params,
            params,
            return_type.as_ref(),
            body,
            *is_async,
            depth,
            before_len,
            hoist_mark,
        );
    }

    fn protocol_method(&mut self, method: &Stmt, depth: usize) {
        let before_len = self.output.len();
        let hoist_mark = self.hoisted_comments.len();
        let method_end = span_end(&method.span);
        self.indent(depth);
        let StmtKind::Function {
            name,
            type_params,
            params,
            return_type,
            is_async,
            ..
        } = &method.kind
        else {
            return;
        };
        if *is_async {
            self.output.push_str("异 ");
        }
        self.output.push_str("法 ");
        self.output.push_str(name);
        self.type_params(type_params);
        self.parameters(params, depth);
        self.type_ref(return_type.as_ref());
        self.output.push('；');
        self.hoist_comments_before(method_end);
        self.emit_trailing_inline_comment_at(method_end);
        self.output.push('\n');
        self.finish_with_hoisted(before_len, depth, hoist_mark);
    }

    fn parameters(&mut self, params: &[Parameter], depth: usize) {
        self.output.push('（');
        for (index, param) in params.iter().enumerate() {
            if index > 0 {
                self.output.push('，');
            }
            if param.variadic {
                self.output.push_str("...");
            }
            self.output.push_str(&param.name);
            self.type_ref(param.type_ref.as_ref());
            if let Some(default) = &param.default {
                self.output.push_str(" 为 ");
                self.expression(default, depth);
            }
        }
        self.output.push('）');
    }

    fn pattern(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Wildcard => self.output.push('_'),
            PatternKind::WildcardTyped(type_ref) => {
                self.output.push('_');
                self.type_ref(Some(type_ref));
            }
            PatternKind::Literal(lit) => self.literal(lit),
            PatternKind::Identifier { name, type_ref } => {
                self.output.push_str(name);
                self.type_ref(type_ref.as_ref());
            }
            PatternKind::Tuple(items) => {
                self.output.push('（');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        self.output.push('，');
                    }
                    self.pattern(item);
                }
                if items.len() == 1 {
                    self.output.push('，');
                }
                self.output.push('）');
            }
            PatternKind::List {
                prefix,
                rest,
                suffix,
            } => {
                self.output.push('【');
                let mut first = true;
                for item in prefix {
                    if !first {
                        self.output.push('，');
                    }
                    first = false;
                    self.pattern(item);
                }
                if let Some(rest_pat) = rest {
                    if !first {
                        self.output.push('，');
                    }
                    first = false;
                    self.output.push_str("...");
                    self.pattern(rest_pat);
                }
                for item in suffix {
                    if !first {
                        self.output.push('，');
                    }
                    first = false;
                    self.pattern(item);
                }
                self.output.push('】');
            }
            PatternKind::Variant {
                enum_path,
                variant,
                args,
            } => {
                if let Some(path) = enum_path {
                    self.output.push_str(&path.to_string());
                    self.output.push('.');
                } else {
                    self.output.push('.');
                }
                self.output.push_str(variant);
                if !args.is_empty() {
                    self.output.push('（');
                    for (index, arg) in args.iter().enumerate() {
                        if index > 0 {
                            self.output.push('，');
                        }
                        self.pattern(arg);
                    }
                    self.output.push('）');
                }
            }
            PatternKind::Or(alternatives) => {
                for (index, alt) in alternatives.iter().enumerate() {
                    if index > 0 {
                        self.output.push_str(" | ");
                    }
                    self.pattern(alt);
                }
            }
        }
    }

    fn expression(&mut self, expression: &Expr, depth: usize) {
        self.expression_with_prec(expression, Precedence::Lowest, depth);
    }

    fn expression_with_prec(&mut self, expression: &Expr, min_prec: Precedence, depth: usize) {
        let own_prec = expr_precedence(expression);
        let needs_parens = own_prec < min_prec;
        if needs_parens {
            self.output.push('（');
        }
        match &expression.kind {
            ExprKind::Literal(literal) => self.literal(literal),
            ExprKind::StringInterpolation(parts) => {
                self.output.push_str("插「");
                for part in parts {
                    match part {
                        InterpolationPart::Literal(text) => {
                            self.output.push_str(&escape_interp(text));
                        }
                        InterpolationPart::Expr(expr) => {
                            self.output.push('{');
                            self.expression(expr, depth);
                            self.output.push('}');
                        }
                    }
                }
                self.output.push('」');
            }
            ExprKind::Lambda {
                params,
                return_type,
                body,
                is_async,
            } => {
                if *is_async {
                    self.output.push_str("异 ");
                }
                self.output.push('法');
                self.parameters(params, depth);
                self.type_ref(return_type.as_ref());
                match body {
                    LambdaBody::Expr(expr) => {
                        self.output.push_str(" => ");
                        self.expression(expr, depth);
                    }
                    LambdaBody::Block(statements) => {
                        self.output.push_str(" 则\n");
                        for stmt in statements {
                            self.statement(stmt, depth + 1);
                        }
                        self.indent(depth);
                        self.output.push('终');
                    }
                }
            }
            ExprKind::Match { subject, arms } => {
                let hoist_mark = self.hoisted_comments.len();
                let before_len = self.output.len();
                self.format_match_inner(
                    subject,
                    arms,
                    &expression.span,
                    depth,
                    false,
                    before_len,
                    hoist_mark,
                );
            }
            ExprKind::Variable(name) => self.output.push_str(name),
            ExprKind::This => self.output.push('此'),
            ExprKind::Super { method } => {
                self.output.push_str("父.");
                self.output.push_str(method);
            }
            ExprKind::List(items) => {
                self.sequence(items, &expression.span, '【', '】', false, depth);
            }
            ExprKind::Tuple(items) => {
                self.sequence(items, &expression.span, '（', '）', items.len() == 1, depth);
            }
            ExprKind::Map(entries) => {
                self.map_literal(entries, &expression.span, depth);
            }
            ExprKind::Unary { operator, right } => {
                self.output.push_str(operator_text(operator));
                if !matches!(operator, TokenKind::Tilde) {
                    self.output.push(' ');
                }
                self.expression_with_prec(right, Precedence::Unary, depth);
            }
            ExprKind::Await { task } => {
                self.output.push_str("候 ");
                self.expression_with_prec(task, Precedence::Unary, depth);
            }
            ExprKind::Binary {
                left,
                operator,
                right,
            } => {
                let prec = binary_precedence(operator);
                self.expression_with_prec(left, prec, depth);
                self.output.push(' ');
                self.output.push_str(operator_text(operator));
                self.output.push(' ');
                // 所有二元运算符均为左结合：右子节点优先级小于等于当前优先级时需保留括号。
                let right_needs_parens = expr_precedence(right) <= prec;
                if right_needs_parens {
                    self.output.push('（');
                    self.expression(right, depth);
                    self.output.push('）');
                } else {
                    self.expression(right, depth);
                }
            }
            ExprKind::TypeTest { value, type_ref } => {
                self.expression_with_prec(value, Precedence::TypeTest, depth);
                self.output.push_str(" 是 ");
                self.output.push_str(&type_ref.name);
            }
            ExprKind::TypeApply { target, type_args } => {
                self.expression_with_prec(target, Precedence::Postfix, depth);
                self.type_args(type_args);
            }
            ExprKind::Call { callee, arguments } => {
                self.expression_with_prec(callee, Precedence::Postfix, depth);
                let args_span_start = span_end(&callee.span);
                let args_span_end = span_end(&expression.span);
                self.call_arguments(arguments, args_span_start, args_span_end, depth);
            }
            ExprKind::Get { object, name } => {
                self.expression_with_prec(object, Precedence::Postfix, depth);
                self.output.push('.');
                self.output.push_str(name);
            }
            ExprKind::Index { object, index } => {
                self.expression_with_prec(object, Precedence::Postfix, depth);
                self.output.push('【');
                self.expression(index, depth);
                self.output.push('】');
            }
            ExprKind::Slice { object, start, end } => {
                self.expression_with_prec(object, Precedence::Postfix, depth);
                self.output.push('【');
                if let Some(start) = start {
                    self.expression(start, depth);
                }
                self.output.push('：');
                if let Some(end) = end {
                    self.expression(end, depth);
                }
                self.output.push('】');
            }
        }
        if needs_parens {
            self.output.push('）');
        }
    }

    fn sequence(
        &mut self,
        items: &[Expr],
        span: &Span,
        open: char,
        close: char,
        force_trailing_comma: bool,
        depth: usize,
    ) {
        let start = span_start(span);
        let end = span_end(span);
        if self.has_comments_inside(start, end) {
            self.hoist_comments_before(start);
            self.output.push(open);
            self.emit_trailing_inline_comment_at((start.0, start.1 + 1));
            self.output.push('\n');
            let mut prev_line = None;
            for (index, item) in items.iter().enumerate() {
                let item_start = span_start(&item.span);
                let item_end = span_end(&item.span);
                self.emit_leading_comments(item_start, depth + 1, &mut prev_line);
                if let Some(prev) = prev_line
                    && self.has_blank_between(prev, item_start.0)
                {
                    self.output.push('\n');
                }
                let item_before = self.output.len();
                let item_hoist_mark = self.hoisted_comments.len();
                self.indent(depth + 1);
                self.expression(item, depth + 1);
                let needs_comma = index + 1 < items.len() || force_trailing_comma;
                if needs_comma {
                    self.output.push('，');
                }
                let comma_end = self.comma_end_after(item_end, end).unwrap_or(item_end);
                self.hoist_comments_before(comma_end);
                self.emit_trailing_inline_comment_at(comma_end);
                self.output.push('\n');
                self.finish_with_hoisted(item_before, depth + 1, item_hoist_mark);
                prev_line = Some(comma_end.0);
            }
            self.emit_leading_comments(end, depth + 1, &mut prev_line);
            self.indent(depth);
            self.output.push(close);
            return;
        }
        self.output.push(open);
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                self.output.push('，');
            }
            self.expression(item, depth);
        }
        if force_trailing_comma {
            self.output.push('，');
        }
        self.output.push(close);
    }

    fn call_arguments(
        &mut self,
        arguments: &[Expr],
        start: (usize, usize),
        end: (usize, usize),
        depth: usize,
    ) {
        if self.has_comments_inside(start, end) {
            self.hoist_comments_before(start);
            let open_pos = self
                .trivia
                .as_ref()
                .and_then(|trivia| trivia.find_first_keyword(start, end, &TokenKind::LeftParen))
                .map(span_end)
                .unwrap_or(start);
            self.output.push('（');
            self.emit_trailing_inline_comment_at(open_pos);
            self.output.push('\n');
            let mut prev_line = None;
            for (index, argument) in arguments.iter().enumerate() {
                let arg_start = span_start(&argument.span);
                let arg_end = span_end(&argument.span);
                self.emit_leading_comments(arg_start, depth + 1, &mut prev_line);
                if let Some(prev) = prev_line
                    && self.has_blank_between(prev, arg_start.0)
                {
                    self.output.push('\n');
                }
                let arg_before = self.output.len();
                let arg_hoist_mark = self.hoisted_comments.len();
                self.indent(depth + 1);
                self.expression(argument, depth + 1);
                if index + 1 < arguments.len() {
                    self.output.push('，');
                }
                let comma_end = self.comma_end_after(arg_end, end).unwrap_or(arg_end);
                self.hoist_comments_before(comma_end);
                self.emit_trailing_inline_comment_at(comma_end);
                self.output.push('\n');
                self.finish_with_hoisted(arg_before, depth + 1, arg_hoist_mark);
                prev_line = Some(comma_end.0);
            }
            self.emit_leading_comments(end, depth + 1, &mut prev_line);
            self.indent(depth);
            self.output.push('）');
            return;
        }
        self.output.push('（');
        for (index, argument) in arguments.iter().enumerate() {
            if index > 0 {
                self.output.push('，');
            }
            self.expression(argument, depth);
        }
        self.output.push('）');
    }

    fn map_literal(&mut self, entries: &[(Expr, Expr)], span: &Span, depth: usize) {
        let start = span_start(span);
        let end = span_end(span);
        if self.has_comments_inside(start, end) {
            self.hoist_comments_before(start);
            self.output.push('{');
            self.emit_trailing_inline_comment_at((start.0, start.1 + 1));
            self.output.push('\n');
            let mut prev_line = None;
            for (index, (key, value)) in entries.iter().enumerate() {
                let entry_start = span_start(&key.span);
                let entry_end = span_end(&value.span);
                self.emit_leading_comments(entry_start, depth + 1, &mut prev_line);
                if let Some(prev) = prev_line
                    && self.has_blank_between(prev, entry_start.0)
                {
                    self.output.push('\n');
                }
                let entry_before = self.output.len();
                let entry_hoist_mark = self.hoisted_comments.len();
                self.indent(depth + 1);
                self.expression(key, depth + 1);
                self.output.push('：');
                self.expression(value, depth + 1);
                if index + 1 < entries.len() {
                    self.output.push('，');
                }
                let comma_end = self.comma_end_after(entry_end, end).unwrap_or(entry_end);
                self.hoist_comments_before(comma_end);
                self.emit_trailing_inline_comment_at(comma_end);
                self.output.push('\n');
                self.finish_with_hoisted(entry_before, depth + 1, entry_hoist_mark);
                prev_line = Some(comma_end.0);
            }
            self.emit_leading_comments(end, depth + 1, &mut prev_line);
            self.indent(depth);
            self.output.push('}');
            return;
        }
        self.output.push('{');
        for (index, (key, value)) in entries.iter().enumerate() {
            if index > 0 {
                self.output.push('，');
            }
            self.expression(key, depth);
            self.output.push('：');
            self.expression(value, depth);
        }
        self.output.push('}');
    }

    fn comma_end_after(
        &self,
        item_end: (usize, usize),
        limit: (usize, usize),
    ) -> Option<(usize, usize)> {
        let trivia = self.trivia.as_ref()?;
        let idx = trivia
            .tokens
            .partition_point(|token| span_start(&token.span) < item_end);
        let token = trivia.tokens.get(idx)?;
        if token.kind == TokenKind::Comma && span_start(&token.span) < limit {
            Some(span_end(&token.span))
        } else {
            None
        }
    }

    fn type_ref(&mut self, type_ref: Option<&TypeRef>) {
        if let Some(type_ref) = type_ref {
            self.output.push('：');
            self.output.push_str(&type_ref.name);
        }
    }

    fn indent(&mut self, depth: usize) {
        self.output.push_str(&"    ".repeat(depth));
    }
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '」' => escaped.push_str("\\」"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn escape_interp(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '」' => escaped.push_str("\\」"),
            '{' => escaped.push_str("{{"),
            '}' => escaped.push_str("}}"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn operator_text(operator: &TokenKind) -> &'static str {
    match operator {
        TokenKind::Plus => "加",
        TokenKind::Minus => "减",
        TokenKind::Star => "乘",
        TokenKind::Slash => "除",
        TokenKind::FloorDiv => "整除",
        TokenKind::Percent => "%",
        TokenKind::Ampersand => "&",
        TokenKind::Pipe => "|",
        TokenKind::Caret => "^",
        TokenKind::Tilde => "~",
        TokenKind::LessLess => "<<",
        TokenKind::GreaterGreater => ">>",
        TokenKind::GreaterGreaterGreater => ">>>",
        TokenKind::Bang | TokenKind::Not => "非",
        TokenKind::EqualEqual => "等于",
        TokenKind::BangEqual => "不等于",
        TokenKind::Greater => "大于",
        TokenKind::GreaterEqual => "不小于",
        TokenKind::Less => "小于",
        TokenKind::LessEqual => "不大于",
        TokenKind::And => "且",
        TokenKind::Or => "或",
        _ => "?",
    }
}

fn compound_operator_text(operator: &TokenKind) -> &'static str {
    match operator {
        TokenKind::Plus => "+=",
        TokenKind::Minus => "-=",
        TokenKind::Star => "*=",
        TokenKind::Slash => "/=",
        TokenKind::Percent => "%=",
        TokenKind::Ampersand => "&=",
        TokenKind::Pipe => "|=",
        TokenKind::Caret => "^=",
        TokenKind::LessLess => "<<=",
        TokenKind::GreaterGreater => ">>=",
        TokenKind::GreaterGreaterGreater => ">>>=",
        _ => "?=",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip_expr_spans(expr: &Expr) -> String {
        match &expr.kind {
            ExprKind::Literal(lit) => format!("Lit({lit:?})"),
            ExprKind::StringInterpolation(parts) => format!(
                "Interp([{}])",
                parts
                    .iter()
                    .map(|p| match p {
                        InterpolationPart::Literal(s) => format!("L({s:?})"),
                        InterpolationPart::Expr(e) => format!("E({})", strip_expr_spans(e)),
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            ExprKind::Lambda { params, body, .. } => format!(
                "Lambda([{}],{})",
                params
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
                match body {
                    LambdaBody::Expr(e) => strip_expr_spans(e),
                    LambdaBody::Block(s) => format!("Block({})", s.len()),
                }
            ),
            ExprKind::Match { subject, arms } => {
                format!("Match({},{})", strip_expr_spans(subject), arms.len())
            }
            ExprKind::Variable(name) => format!("Var({name})"),
            ExprKind::This => "This".into(),
            ExprKind::Super { method } => format!("Super({method})"),
            ExprKind::List(items) => format!(
                "List([{}])",
                items
                    .iter()
                    .map(strip_expr_spans)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            ExprKind::Tuple(items) => format!(
                "Tuple([{}])",
                items
                    .iter()
                    .map(strip_expr_spans)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            ExprKind::Map(entries) => format!(
                "Map([{}])",
                entries
                    .iter()
                    .map(|(k, v)| format!("{}=>{}", strip_expr_spans(k), strip_expr_spans(v)))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            ExprKind::Unary { operator, right } => {
                format!("Unary({operator:?},{})", strip_expr_spans(right))
            }
            ExprKind::Await { task } => format!("Await({})", strip_expr_spans(task)),
            ExprKind::Binary {
                left,
                operator,
                right,
            } => format!(
                "Bin({},{operator:?},{})",
                strip_expr_spans(left),
                strip_expr_spans(right)
            ),
            ExprKind::TypeTest { value, type_ref } => {
                format!("Is({},{})", strip_expr_spans(value), type_ref.name)
            }
            ExprKind::TypeApply { target, type_args } => format!(
                "TypeApply({},[{}])",
                strip_expr_spans(target),
                type_args
                    .iter()
                    .map(|ty| ty.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            ExprKind::Call { callee, arguments } => format!(
                "Call({},[{}])",
                strip_expr_spans(callee),
                arguments
                    .iter()
                    .map(strip_expr_spans)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            ExprKind::Get { object, name } => format!("Get({},{name})", strip_expr_spans(object)),
            ExprKind::Index { object, index } => {
                format!(
                    "Idx({},{})",
                    strip_expr_spans(object),
                    strip_expr_spans(index)
                )
            }
            ExprKind::Slice { object, start, end } => format!(
                "Slice({},{},{})",
                strip_expr_spans(object),
                start.as_deref().map(strip_expr_spans).unwrap_or_default(),
                end.as_deref().map(strip_expr_spans).unwrap_or_default()
            ),
        }
    }

    fn expr_of(source: &str) -> String {
        let statements = crate::parse(source).expect("source parses");
        let StmtKind::Print(expr) = &statements[0].kind else {
            panic!("expected print statement");
        };
        strip_expr_spans(expr)
    }

    #[test]
    fn output_is_parseable_and_idempotent() {
        let source = "公 异 法 求和（甲：数|文，乙）则\n若 甲 等于 乙 则 归 甲；否则 归 乙；终\n终\n定 工作：任务<数|文> 为 求和（1，2）；\n言 候 工作；";
        let first = format(&crate::parse(source).unwrap());
        let second = format(&crate::parse(&first).unwrap());
        assert_eq!(first, second);
        assert!(first.starts_with("公 异 法 求和"));
    }

    #[test]
    fn single_element_tuple_keeps_its_disambiguating_comma() {
        let first = format(&crate::parse("言 （值，）；").unwrap());
        assert_eq!(first, "言 （值，）；\n");

        let reparsed = crate::parse(&first).unwrap();
        let StmtKind::Print(Expr {
            kind: ExprKind::Tuple(items),
            ..
        }) = &reparsed[0].kind
        else {
            panic!("单元素元组格式化后必须仍为元组");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(format(&reparsed), first);
    }

    #[test]
    fn preserves_binary_type_annotations_and_standard_calls() {
        let source = "引「标准:字节」为 字节；定 数据：字节串 为 字节.从数列（【0，255】）；言 字节.长度（数据）；";
        let formatted = format(&crate::parse(source).unwrap());
        assert!(formatted.contains("数据：字节串"));
        assert!(formatted.contains("字节.从数列"));
        assert_eq!(formatted, format(&crate::parse(&formatted).unwrap()));
    }

    #[test]
    fn qualified_types_inheritance_and_reexports_are_idempotent() {
        let source = r#"
            公 引「base.yx」为 基础；
            公 类 按钮 承 基础.视图 纳 基础.可描述，协议.可点击 则
                公 域 内容：列<基础.视图|基础.窗口?>；
                公 法 包装（值：法（基础.视图）：基础.窗口）：任务<基础.视图> 则
                    若 此.内容 是 基础.按钮 则 归 此.内容；终
                    归 此.内容；
                终
            终
        "#;
        let first = format(&crate::parse(source).unwrap());
        let second = format(&crate::parse(&first).unwrap());
        assert_eq!(first, second);
        assert!(first.contains("公 引「base.yx」为 基础；"));
        assert!(first.contains("承 基础.视图 纳 基础.可描述，协议.可点击"));
        assert!(first.contains("列<基础.视图|基础.窗口?>"));
        assert!(first.contains("法（基础.视图）：基础.窗口"));
        assert!(!first.contains("基础 . 视图"));
    }

    #[test]
    fn preserves_comments_and_logical_blank_lines() {
        let source = r#"// 文件头注释
# 兼容井号注释
引「标准:文件」为 文件；
引「标准:文字」为 文字；

// 构建说明
公 法 计算（甲：数，乙：数）：数 则
    // 计算前
    定 和 为 甲 加 乙； // 行尾说明

    // 判断分支
    若 和 大于 10 则 // 分支头注
        // 分支内注
        归 和；
        // 分支尾注
    否则 // 否则注
        // 否则内注
        归 0；
    终 // 终注
终

// 文件尾注释
"#;
        let first = format_source(source).unwrap();
        let second = format_source(&first).unwrap();
        assert_eq!(first, second);
        for expected in [
            "// 文件头注释",
            "# 兼容井号注释",
            "// 构建说明",
            "// 计算前",
            "定 和 为 甲 加 乙； // 行尾说明",
            "// 判断分支",
            "若 和 大于 10 则 // 分支头注",
            "// 分支内注",
            "// 分支尾注",
            "否则 // 否则注",
            "// 否则内注",
            "终 // 终注",
            "// 文件尾注释",
        ] {
            assert!(
                first.contains(expected),
                "missing comment `{expected}` in:\n{first}"
            );
        }
        // 连续引入无空行时保持紧凑，分组空行得以保留
        assert!(
            first.contains("引「标准:文件」为 文件；\n引「标准:文字」为 文字；\n\n// 构建说明")
        );
        assert!(first.contains("定 和 为 甲 加 乙； // 行尾说明\n\n    // 判断分支"));
    }

    #[test]
    fn preserves_comment_only_files_and_collection_comments() {
        let only_comments = "// 仅注释文件\n\n# 第二条\n";
        let formatted_only = format_source(only_comments).unwrap();
        assert_eq!(formatted_only, only_comments);
        assert_eq!(format_source(&formatted_only).unwrap(), formatted_only);

        let with_list_comments = r#"定 表 为 【
    // 第一项
    1， // 行尾一

    // 第二项
    2
】；
定 典 为 {
    // 键甲
    「甲」：1， // 甲值
    「乙」：2
}；
"#;
        let first = format_source(with_list_comments).unwrap();
        let second = format_source(&first).unwrap();
        assert_eq!(first, second);
        assert!(first.contains("// 第一项"));
        assert!(first.contains("1， // 行尾一"));
        assert!(first.contains("// 第二项"));
        assert!(first.contains("// 键甲"));
        assert!(first.contains("「甲」：1， // 甲值"));
    }

    #[test]
    fn preserves_try_catch_and_class_comments() {
        let source = r#"// 示例类
类 服务 则
    // 字段注
    公 域 名称：文 为 「默认」； // 字段尾注

    // 方法注
    公 法 执行（）则
        试 则
            // 试内注
            言 此.名称；
        救 错 则 // 救头注
            // 救内注
            言 错；
        终
    终
终
"#;
        let first = format_source(source).unwrap();
        let second = format_source(&first).unwrap();
        assert_eq!(first, second);
        for expected in [
            "// 示例类",
            "// 字段注",
            "公 域 名称：文 为 「默认」； // 字段尾注",
            "// 方法注",
            "// 试内注",
            "救 错 则 // 救头注",
            "// 救内注",
        ] {
            assert!(
                first.contains(expected),
                "missing `{expected}` in:\n{first}"
            );
        }
    }

    #[test]
    fn precedence_removes_redundant_parens_and_preserves_ast() {
        let cases = [
            ("言 甲 加 乙 加 丙 加 丁；", "言 甲 加 乙 加 丙 加 丁；\n"),
            ("言 甲 加 乙 乘 丙；", "言 甲 加 乙 乘 丙；\n"),
            ("言 （甲 加 乙） 乘 丙；", "言 （甲 加 乙） 乘 丙；\n"),
            ("言 甲 减 （乙 减 丙）；", "言 甲 减 （乙 减 丙）；\n"),
            ("言 甲 减 乙 减 丙；", "言 甲 减 乙 减 丙；\n"),
            ("言 甲 除 （乙 乘 丙）；", "言 甲 除 （乙 乘 丙）；\n"),
            (
                "言 甲 等于 乙 且 丙 不等于 丁 或 戊 大于 0；",
                "言 甲 等于 乙 且 丙 不等于 丁 或 戊 大于 0；\n",
            ),
            ("言 （甲 或 乙） 且 丙；", "言 （甲 或 乙） 且 丙；\n"),
            ("言 非 （甲 等于 乙）；", "言 非 （甲 等于 乙）；\n"),
            ("言 非 甲.检查（）；", "言 非 甲.检查（）；\n"),
            ("言 （候 任务）.结果；", "言 （候 任务）.结果；\n"),
            ("言 候 任务.结果；", "言 候 任务.结果；\n"),
            ("言 （甲 加 乙）.长度；", "言 （甲 加 乙）.长度；\n"),
            ("言 甲 是 文 等于 真；", "言 甲 是 文 等于 真；\n"),
            ("言 （甲 等于 乙） 是 理；", "言 （甲 等于 乙） 是 理；\n"),
            ("言 非 （甲 是 文）；", "言 非 （甲 是 文）；\n"),
            ("言 甲 大于 1 是 理；", "言 甲 大于 1 是 理；\n"),
        ];
        for (input, expected) in cases {
            let formatted = format_source(input).unwrap();
            assert_eq!(formatted, expected, "input: {input}");
            assert_eq!(
                expr_of(input),
                expr_of(&formatted),
                "AST changed for input: {input} -> {formatted}"
            );
            assert_eq!(format_source(&formatted).unwrap(), formatted);
        }
    }

    #[test]
    fn escapes_carriage_return_and_tab_losslessly() {
        let source = "定 文本 为 「行一\\r\\n\\t列二\\\\「内\\」」；\n";
        let formatted = format_source(source).unwrap();
        assert!(!formatted.contains('\r'), "must not emit raw CR");
        assert!(!formatted.contains('\t'), "must not emit raw TAB");
        assert!(formatted.contains("\\r\\n\\t"));
        assert_eq!(format_source(&formatted).unwrap(), formatted);
        let original_ast = crate::parse(source).unwrap();
        let reparsed_ast = crate::parse(&formatted).unwrap();
        let StmtKind::Let {
            value:
                Expr {
                    kind: ExprKind::Literal(Literal::String(orig)),
                    ..
                },
            ..
        } = &original_ast[0].kind
        else {
            panic!("expected string literal");
        };
        let StmtKind::Let {
            value:
                Expr {
                    kind: ExprKind::Literal(Literal::String(re)),
                    ..
                },
            ..
        } = &reparsed_ast[0].kind
        else {
            panic!("expected string literal");
        };
        assert_eq!(orig, re);
    }

    #[test]
    fn single_line_blocks_with_trailing_comment_keep_comment_at_end() {
        let source = "若 甲 则 言 1；终 // 整行尾注\n";
        let formatted = format_source(source).unwrap();
        assert_eq!(formatted, "若 甲 则\n    言 1；\n终 // 整行尾注\n");
        assert_eq!(format_source(&formatted).unwrap(), formatted);
    }

    #[test]
    fn hoisted_outer_comments_stay_outside_multiline_collections() {
        let source = "定 表 为 // 外层注释\n    【\n        // 内层注释\n        1\n    】；\n";
        let first = format_source(source).unwrap();
        let second = format_source(&first).unwrap();
        assert_eq!(first, second);
        assert!(
            first.starts_with("// 外层注释\n定 表 为 【\n    // 内层注释\n    1\n】；\n"),
            "unexpected formatting:\n{first}"
        );
    }

    #[test]
    fn all_example_files_format_idempotently() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let mut stack = vec![root];
        let mut checked = 0usize;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("yx") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    let Ok(first) = format_source_named(&source, path.display().to_string()) else {
                        continue;
                    };
                    let second = format_source_named(&first, path.display().to_string())
                        .unwrap_or_else(|err| {
                            panic!("formatted {} failed to reparse: {err}", path.display())
                        });
                    assert_eq!(
                        first,
                        second,
                        "formatter not idempotent on {}",
                        path.display()
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 0, "expected at least one .yx example");
    }
}
