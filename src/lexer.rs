use crate::source::{SourceFile, Span};
use crate::token::{InterpTokenPart, Token, TokenKind};
use std::fmt;
use std::path::Path;
use std::rc::Rc;

const MAX_INTERP_NESTING: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub message: String,
    pub line: usize,
    pub column: usize,
    pub span: Span,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.span.render("词法有误", &self.message))
    }
}

impl std::error::Error for LexError {}

pub fn scan(source: &str) -> Result<Vec<Token>, LexError> {
    scan_named(source, "<文句>")
}

pub fn scan_named(source: &str, name: impl Into<String>) -> Result<Vec<Token>, LexError> {
    let name = name.into();
    if let Err(error) =
        crate::package::validate_module_source_size(Path::new(&name), source.len() as u64)
    {
        let span = Span::new(SourceFile::new(name, ""), 1, 1, 1, 1);
        return Err(LexError {
            message: format!("[{}] {}", error.code(), error.diagnostic_message()),
            line: 1,
            column: 1,
            span,
        });
    }
    Scanner::new(SourceFile::new(name, source)).scan_tokens()
}

pub(crate) fn scan_fragment(
    fragment: &str,
    source: Rc<SourceFile>,
    line: usize,
    column: usize,
) -> Result<Vec<Token>, LexError> {
    Scanner {
        chars: fragment.chars().collect(),
        current: 0,
        line,
        column,
        source,
    }
    .scan_tokens()
}

struct Scanner {
    chars: Vec<char>,
    current: usize,
    line: usize,
    column: usize,
    source: Rc<SourceFile>,
}

impl Scanner {
    fn new(source: Rc<SourceFile>) -> Self {
        Self {
            chars: source.text.chars().collect(),
            current: 0,
            line: 1,
            column: 1,
            source,
        }
    }

    fn scan_tokens(mut self) -> Result<Vec<Token>, LexError> {
        let mut tokens = Vec::new();
        while !self.at_end() {
            let line = self.line;
            let column = self.column;
            let c = self.advance();
            let kind = match c {
                ' ' | '\t' | '\r' => continue,
                '\n' => continue,
                '(' | '（' => TokenKind::LeftParen,
                ')' | '）' => TokenKind::RightParen,
                '[' | '【' => TokenKind::LeftBracket,
                ']' | '】' => TokenKind::RightBracket,
                '{' => TokenKind::LeftBrace,
                '}' => TokenKind::RightBrace,
                ',' | '，' => TokenKind::Comma,
                ':' | '：' => TokenKind::Colon,
                '.' if self.peek() == Some('.') && self.peek_next() == Some('.') => {
                    self.advance();
                    self.advance();
                    TokenKind::DotDotDot
                }
                '.' => TokenKind::Dot,
                ';' | '；' => TokenKind::Semicolon,
                '|' if self.take_if('=') => TokenKind::PipeEqual,
                '|' => TokenKind::Pipe,
                '&' if self.take_if('=') => TokenKind::AmpersandEqual,
                '&' => TokenKind::Ampersand,
                '^' if self.take_if('=') => TokenKind::CaretEqual,
                '^' => TokenKind::Caret,
                '~' => TokenKind::Tilde,
                '?' | '？' => TokenKind::Question,
                '+' if self.take_if('=') => TokenKind::PlusEqual,
                '+' => TokenKind::Plus,
                '-' if self.take_if('=') => TokenKind::MinusEqual,
                '-' => TokenKind::Minus,
                '*' if self.take_if('=') => TokenKind::StarEqual,
                '*' | '×' => TokenKind::Star,
                '/' if self.peek() == Some('/') => {
                    while self.peek().is_some_and(|next| next != '\n') {
                        self.advance();
                    }
                    continue;
                }
                '/' if self.take_if('=') => TokenKind::SlashEqual,
                '/' | '÷' => TokenKind::Slash,
                '%' if self.take_if('=') => TokenKind::PercentEqual,
                '%' => TokenKind::Percent,
                '#' => {
                    while self.peek().is_some_and(|next| next != '\n') {
                        self.advance();
                    }
                    continue;
                }
                '!' if self.take_if('=') => TokenKind::BangEqual,
                '!' => TokenKind::Bang,
                '=' if self.take_if('=') => TokenKind::EqualEqual,
                '=' if self.take_if('>') => TokenKind::FatArrow,
                '=' => {
                    return Err(self.error(line, column, "赋值请用“令…为…”或“置…为…”"));
                }
                '>' if self.take_if('=') => TokenKind::GreaterEqual,
                '>' if self.take_if('>') => {
                    if self.take_if('>') {
                        if self.take_if('=') {
                            TokenKind::GreaterGreaterGreaterEqual
                        } else {
                            TokenKind::GreaterGreaterGreater
                        }
                    } else if self.take_if('=') {
                        TokenKind::GreaterGreaterEqual
                    } else {
                        TokenKind::GreaterGreater
                    }
                }
                '>' => TokenKind::Greater,
                '<' if self.take_if('=') => TokenKind::LessEqual,
                '<' if self.take_if('<') => {
                    if self.take_if('=') {
                        TokenKind::LessLessEqual
                    } else {
                        TokenKind::LessLess
                    }
                }
                '<' => TokenKind::Less,
                '"' => TokenKind::String(self.string('"', line, column)?),
                '“' => TokenKind::String(self.string('”', line, column)?),
                '「' => TokenKind::String(self.string('」', line, column)?),
                c if c.is_ascii_digit() => self.number(c, line, column)?,
                c if is_identifier_char(c) => self.identifier_or_interp(c, line, column)?,
                other => {
                    return Err(self.error(line, column, format!("不识字符“{other}”")));
                }
            };
            tokens.push(Token::new(
                kind,
                Span::new(self.source.clone(), line, column, self.line, self.column),
            ));
        }
        tokens.push(Token::new(
            TokenKind::Eof,
            Span::new(
                self.source.clone(),
                self.line,
                self.column,
                self.line,
                self.column,
            ),
        ));
        Ok(tokens)
    }

    fn string(&mut self, closing: char, line: usize, column: usize) -> Result<String, LexError> {
        let mut value = String::new();
        while let Some(c) = self.peek() {
            if c == closing {
                self.advance();
                return Ok(value);
            }
            if c == '\n' {
                value.push(self.advance());
                continue;
            }
            if c == '\\' {
                self.advance();
                let escaped = self
                    .peek()
                    .ok_or_else(|| self.error(line, column, "字符串未闭合"))?;
                self.advance();
                value.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '"' => '"',
                    '\\' => '\\',
                    other => other,
                });
                continue;
            }
            value.push(self.advance());
        }
        Err(self.error(line, column, "字符串未闭合"))
    }

    fn number(&mut self, first: char, line: usize, column: usize) -> Result<TokenKind, LexError> {
        if first == '0'
            && let Some(prefix @ ('x' | 'X' | 'b' | 'B' | 'o' | 'O')) = self.peek()
        {
            self.advance();
            let (radix, label): (u32, &str) = match prefix {
                'x' | 'X' => (16, "十六进制"),
                'b' | 'B' => (2, "二进制"),
                'o' | 'O' => (8, "八进制"),
                _ => unreachable!(),
            };
            let mut raw = format!("0{prefix}");
            let mut digits = String::new();
            let mut prev_underscore = false;
            while let Some(c) = self.peek() {
                if c == '_' {
                    if digits.is_empty() || prev_underscore {
                        return Err(self.error(line, column, format!("{label}数值下划线位置无效")));
                    }
                    prev_underscore = true;
                    raw.push(self.advance());
                } else if c.is_digit(radix) {
                    prev_underscore = false;
                    let ch = self.advance();
                    raw.push(ch);
                    digits.push(ch);
                } else if c.is_ascii_alphanumeric() {
                    raw.push(self.advance());
                    return Err(self.error(
                        line,
                        column,
                        format!("{label}数值“{raw}”包含非法数字"),
                    ));
                } else {
                    break;
                }
            }
            if digits.is_empty() || prev_underscore {
                return Err(self.error(line, column, format!("{label}数值“{raw}”无效")));
            }
            let value = u64::from_str_radix(&digits, radix)
                .map_err(|_| self.error(line, column, format!("{label}数值“{raw}”超出范围")))?;
            if value <= i64::MAX as u64 {
                return Ok(TokenKind::Int(value as i64));
            }
            if value == i64::MIN.unsigned_abs() {
                return Ok(TokenKind::Number(value as f64));
            }
            return Err(self.error(
                line,
                column,
                format!("{label}数值“{raw}”超出 64 位有符号整数范围"),
            ));
        }

        let mut raw = first.to_string();
        let mut clean = first.to_string();
        let mut prev_underscore = false;
        let mut is_float = false;
        while let Some(c) = self.peek() {
            if c == '_' {
                if prev_underscore {
                    return Err(self.error(line, column, "数值字面量不可连续使用下划线"));
                }
                prev_underscore = true;
                raw.push(self.advance());
            } else if c.is_ascii_digit() {
                prev_underscore = false;
                let ch = self.advance();
                raw.push(ch);
                clean.push(ch);
            } else {
                break;
            }
        }
        if prev_underscore {
            return Err(self.error(line, column, format!("数值“{raw}”不可以下划线结尾")));
        }

        if self.peek() == Some('.') && self.peek_next().is_some_and(|c| c.is_ascii_digit()) {
            is_float = true;
            let dot = self.advance();
            raw.push(dot);
            clean.push(dot);
            let mut frac_underscore = false;
            while let Some(c) = self.peek() {
                if c == '_' {
                    if frac_underscore {
                        return Err(self.error(line, column, "数值字面量不可连续使用下划线"));
                    }
                    frac_underscore = true;
                    raw.push(self.advance());
                } else if c.is_ascii_digit() {
                    frac_underscore = false;
                    let ch = self.advance();
                    raw.push(ch);
                    clean.push(ch);
                } else {
                    break;
                }
            }
            if frac_underscore {
                return Err(self.error(line, column, format!("数值“{raw}”不可以下划线结尾")));
            }
        }

        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            let exp_char = self.advance();
            raw.push(exp_char);
            clean.push(exp_char);
            if matches!(self.peek(), Some('+' | '-')) {
                let sign = self.advance();
                raw.push(sign);
                clean.push(sign);
            }
            let mut exp_digits = 0usize;
            let mut exp_underscore = false;
            while let Some(c) = self.peek() {
                if c == '_' {
                    if exp_digits == 0 || exp_underscore {
                        return Err(self.error(line, column, "科学计数法指数下划线位置无效"));
                    }
                    exp_underscore = true;
                    raw.push(self.advance());
                } else if c.is_ascii_digit() {
                    exp_underscore = false;
                    exp_digits += 1;
                    let ch = self.advance();
                    raw.push(ch);
                    clean.push(ch);
                } else {
                    break;
                }
            }
            if exp_digits == 0 || exp_underscore {
                return Err(self.error(line, column, format!("数值“{raw}”指数部分无效")));
            }
        }

        if !is_float && let Ok(value) = clean.parse::<i64>() {
            return Ok(TokenKind::Int(value));
        }

        let value = clean
            .parse::<f64>()
            .map_err(|_| self.error(line, column, format!("数值“{raw}”无效")))?;
        if !value.is_finite() {
            return Err(self.error(line, column, format!("数值“{raw}”超出范围")));
        }
        Ok(TokenKind::Number(value))
    }

    fn identifier_or_interp(
        &mut self,
        first: char,
        line: usize,
        column: usize,
    ) -> Result<TokenKind, LexError> {
        let mut text = first.to_string();
        while self.peek().is_some_and(is_identifier_char) {
            text.push(self.advance());
        }
        if text == "插"
            && let Some(opening @ ('「' | '"' | '“')) = self.peek()
        {
            self.advance();
            let closing = match opening {
                '「' => '」',
                '"' => '"',
                _ => '”',
            };
            return self.interpolated_string(closing, line, column);
        }
        Ok(keyword(&text).unwrap_or(TokenKind::Identifier(text)))
    }

    fn interpolated_string(
        &mut self,
        closing: char,
        line: usize,
        column: usize,
    ) -> Result<TokenKind, LexError> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        while let Some(c) = self.peek() {
            if c == closing {
                self.advance();
                if !literal.is_empty() || parts.is_empty() {
                    parts.push(InterpTokenPart::Literal(literal));
                }
                return Ok(TokenKind::InterpString(parts));
            }
            if c == '\\' {
                self.advance();
                let escaped = self
                    .peek()
                    .ok_or_else(|| self.error(line, column, "插值字符串未闭合"))?;
                self.advance();
                literal.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '"' => '"',
                    '\\' => '\\',
                    other => other,
                });
                continue;
            }
            if c == '{' {
                self.advance();
                if self.take_if('{') {
                    literal.push('{');
                    continue;
                }
                if !literal.is_empty() {
                    parts.push(InterpTokenPart::Literal(std::mem::take(&mut literal)));
                }
                let expr_line = self.line;
                let expr_column = self.column;
                let mut expr_source = String::new();
                self.scan_interp_expr(&mut expr_source, expr_line, expr_column, 1)?;
                if expr_source.trim().is_empty() {
                    return Err(self.error(expr_line, expr_column, "插值占位“{}”不可为空"));
                }
                parts.push(InterpTokenPart::Expr {
                    source: expr_source,
                    line: expr_line,
                    column: expr_column,
                });
                continue;
            }
            if c == '}' {
                let brace_line = self.line;
                let brace_col = self.column;
                self.advance();
                if self.take_if('}') {
                    literal.push('}');
                    continue;
                }
                return Err(self.error(
                    brace_line,
                    brace_col,
                    "插值字符串中发现未转义的“}”，请写作“}}”",
                ));
            }
            literal.push(self.advance());
        }
        Err(self.error(line, column, "插值字符串未闭合"))
    }

    fn scan_interp_expr(
        &mut self,
        buf: &mut String,
        start_line: usize,
        start_col: usize,
        depth: usize,
    ) -> Result<(), LexError> {
        if depth > MAX_INTERP_NESTING {
            return Err(self.error(start_line, start_col, "插值嵌套深度不得超过 32 层"));
        }
        let mut brace_depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                '}' => {
                    self.advance();
                    if brace_depth == 0 {
                        return Ok(());
                    }
                    brace_depth -= 1;
                    buf.push('}');
                }
                '{' => {
                    brace_depth += 1;
                    buf.push(self.advance());
                }
                '"' | '“' | '「' => {
                    let is_interp = ends_with_standalone_interp_prefix(buf);
                    let opening = self.advance();
                    let closing = match opening {
                        '"' => '"',
                        '“' => '”',
                        _ => '」',
                    };
                    buf.push(opening);
                    self.scan_nested_string(closing, is_interp, buf, start_line, start_col, depth)?;
                }
                '/' if self.peek_next() == Some('/') => {
                    while self.peek().is_some_and(|next| next != '\n') {
                        buf.push(self.advance());
                    }
                }
                '#' => {
                    while self.peek().is_some_and(|next| next != '\n') {
                        buf.push(self.advance());
                    }
                }
                _ => {
                    buf.push(self.advance());
                }
            }
        }
        Err(self.error(start_line, start_col, "插值表达式未闭合"))
    }

    fn scan_nested_string(
        &mut self,
        closing: char,
        is_interp: bool,
        buf: &mut String,
        start_line: usize,
        start_col: usize,
        depth: usize,
    ) -> Result<(), LexError> {
        while let Some(c) = self.peek() {
            if c == closing {
                buf.push(self.advance());
                return Ok(());
            }
            if c == '\\' {
                buf.push(self.advance());
                let escaped = self
                    .peek()
                    .ok_or_else(|| self.error(start_line, start_col, "字符串未闭合"))?;
                buf.push(self.advance());
                let _ = escaped;
                continue;
            }
            if is_interp && c == '{' {
                buf.push(self.advance());
                if self.peek() == Some('{') {
                    buf.push(self.advance());
                    continue;
                }
                self.scan_interp_expr(buf, start_line, start_col, depth + 1)?;
                buf.push('}');
                continue;
            }
            buf.push(self.advance());
        }
        Err(self.error(start_line, start_col, "字符串未闭合"))
    }

    fn advance(&mut self) -> char {
        let c = self.chars[self.current];
        self.current += 1;
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        c
    }

    fn take_if(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.current).copied()
    }

    fn peek_next(&self) -> Option<char> {
        self.chars.get(self.current + 1).copied()
    }

    fn at_end(&self) -> bool {
        self.current >= self.chars.len()
    }

    fn error(&self, line: usize, column: usize, message: impl Into<String>) -> LexError {
        LexError {
            message: message.into(),
            line,
            column,
            span: Span::new(self.source.clone(), line, column, self.line, self.column),
        }
    }
}

fn ends_with_standalone_interp_prefix(buf: &str) -> bool {
    let mut chars = buf.chars().rev();
    if chars.next() != Some('插') {
        return false;
    }
    !chars.next().is_some_and(is_identifier_char)
}

fn is_identifier_char(c: char) -> bool {
    !c.is_whitespace()
        && !matches!(
            c,
            '(' | ')'
                | '（'
                | '）'
                | '['
                | ']'
                | '【'
                | '】'
                | '{'
                | '}'
                | ','
                | '，'
                | ':'
                | '：'
                | '.'
                | ';'
                | '；'
                | '+'
                | '-'
                | '*'
                | '×'
                | '/'
                | '÷'
                | '%'
                | '&'
                | '^'
                | '~'
                | '!'
                | '='
                | '>'
                | '<'
                | '"'
                | '“'
                | '”'
                | '「'
                | '」'
                | '#'
                | '|'
                | '?'
                | '？'
        )
}

fn keyword(text: &str) -> Option<TokenKind> {
    Some(match text {
        "令" => TokenKind::Let,
        "定" => TokenKind::Const,
        "置" => TokenKind::Set,
        "为" => TokenKind::Be,
        "言" => TokenKind::Print,
        "若" => TokenKind::If,
        "则" => TokenKind::Then,
        "否则若" | "或若" => TokenKind::ElseIf,
        "否则" => TokenKind::Else,
        "终" => TokenKind::End,
        "当" => TokenKind::While,
        "逐" => TokenKind::For,
        "于" => TokenKind::In,
        "跳出" => TokenKind::Break,
        "继续" => TokenKind::Continue,
        "法" => TokenKind::Function,
        "异" => TokenKind::Async,
        "候" => TokenKind::Await,
        "类" => TokenKind::Class,
        "枚" => TokenKind::Enum,
        "承" => TokenKind::Inherit,
        "协" => TokenKind::Protocol,
        "纳" => TokenKind::Implements,
        "匹" => TokenKind::Match,
        "案" => TokenKind::Case,
        "域" => TokenKind::Field,
        "私" => TokenKind::Private,
        "只" => TokenKind::Readonly,
        "静" => TokenKind::Static,
        "公" => TokenKind::Public,
        "此" => TokenKind::This,
        "父" => TokenKind::Super,
        "是" => TokenKind::Is,
        "引" => TokenKind::Import,
        "作" => TokenKind::As,
        "归" => TokenKind::Return,
        "试" => TokenKind::Try,
        "救" => TokenKind::Catch,
        "终了" => TokenKind::Finally,
        "抛" => TokenKind::Throw,
        "真" => TokenKind::True,
        "假" => TokenKind::False,
        "空" => TokenKind::Nil,
        "且" => TokenKind::And,
        "或" => TokenKind::Or,
        "非" => TokenKind::Not,
        "加" => TokenKind::Plus,
        "减" => TokenKind::Minus,
        "乘" => TokenKind::Star,
        "除" => TokenKind::Slash,
        "整除" => TokenKind::FloorDiv,
        "等于" => TokenKind::EqualEqual,
        "不等于" => TokenKind::BangEqual,
        "大于" => TokenKind::Greater,
        "不小于" | "大于等于" => TokenKind::GreaterEqual,
        "小于" => TokenKind::Less,
        "不大于" | "小于等于" => TokenKind::LessEqual,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_chinese_syntax() {
        let tokens = scan("令 年岁 为 18；若 年岁 不小于 18 则 言「已长成」；终").unwrap();
        assert!(
            tokens
                .iter()
                .any(|token| token.kind == TokenKind::GreaterEqual)
        );
        assert!(
            tokens
                .iter()
                .any(|token| token.kind == TokenKind::String("已长成".into()))
        );
    }

    #[test]
    fn lexical_errors_render_source_excerpt() {
        let error = scan_named("言 ”；", "词法例.yx").unwrap_err();
        let rendered = error.to_string();
        assert!(rendered.contains("词法例.yx:1:3"));
        assert!(rendered.contains("言 ”；"));
        assert!(rendered.contains('^'));
    }
}
