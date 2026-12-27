use crate::source::Span;
use crate::token::TokenKind;
use std::fmt;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TypePathSegment {
    pub name: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TypePath {
    pub segments: Vec<TypePathSegment>,
    pub span: Span,
}

impl TypePath {
    pub fn single(name: impl Into<String>, span: Span) -> Self {
        Self::new(vec![TypePathSegment {
            name: name.into(),
            span,
        }])
    }

    pub fn new(segments: Vec<TypePathSegment>) -> Self {
        debug_assert!(!segments.is_empty());
        let span = segments
            .first()
            .expect("type path has a first segment")
            .span
            .through(&segments.last().expect("type path has a last segment").span);
        Self { segments, span }
    }

    pub fn is_single(&self, name: &str) -> bool {
        matches!(self.segments.as_slice(), [segment] if segment.name == name)
    }

    pub fn single_name(&self) -> Option<&str> {
        match self.segments.as_slice() {
            [segment] => Some(&segment.name),
            _ => None,
        }
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().map(|segment| segment.name.as_str())
    }
}

impl fmt::Display for TypePath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                formatter.write_str(".")?;
            }
            formatter.write_str(&segment.name)?;
        }
        Ok(())
    }
}

impl Hash for TypePath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for segment in &self.segments {
            segment.name.hash(state);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TypeKind {
    Named(TypePath),
    Union(Vec<TypeKind>),
    Nullable(Box<TypeKind>),
    Generic {
        base: TypePath,
        arguments: Vec<TypeKind>,
    },
    Function {
        parameters: Vec<TypeKind>,
        result: Box<TypeKind>,
    },
}

impl fmt::Display for TypeKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(path) => write!(formatter, "{path}"),
            Self::Union(types) => {
                for (index, ty) in types.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str("|")?;
                    }
                    write!(formatter, "{ty}")?;
                }
                Ok(())
            }
            Self::Nullable(ty) => write!(formatter, "{ty}?"),
            Self::Generic { base, arguments } => {
                write!(formatter, "{base}<")?;
                for (index, argument) in arguments.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str("，")?;
                    }
                    write!(formatter, "{argument}")?;
                }
                formatter.write_str(">")
            }
            Self::Function { parameters, result } => {
                formatter.write_str("法（")?;
                for (index, parameter) in parameters.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str("，")?;
                    }
                    write!(formatter, "{parameter}")?;
                }
                write!(formatter, "）：{result}")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    pub kind: TypeKind,
    /// 稳定的规范拼写，供诊断、文档和旧 API 使用。
    pub name: String,
    pub span: Span,
}

impl TypeRef {
    pub fn new(kind: TypeKind, span: Span) -> Self {
        let name = kind.to_string();
        Self { kind, name, span }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    pub name: String,
    pub type_ref: Option<TypeRef>,
    pub default: Option<Expr>,
    pub variadic: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InterpolationPart {
    Literal(String),
    Expr(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum LambdaBody {
    Expr(Box<Expr>),
    Block(Vec<Stmt>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<TypePath>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariantField {
    pub name: Option<String>,
    pub type_ref: TypeRef,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariantDecl {
    pub name: String,
    pub fields: Vec<EnumVariantField>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchArmBody {
    Expr(Box<Expr>),
    Stmt(Box<Stmt>),
    Block(Vec<Stmt>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: MatchArmBody,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

impl Pattern {
    pub fn new(kind: PatternKind, span: Span) -> Self {
        Self { kind, span }
    }

    pub fn bound_names(&self) -> Vec<(&str, &Span)> {
        let mut names = Vec::new();
        self.collect_bound_names(&mut names);
        names
    }

    fn collect_bound_names<'a>(&'a self, out: &mut Vec<(&'a str, &'a Span)>) {
        match &self.kind {
            PatternKind::Wildcard | PatternKind::WildcardTyped(_) | PatternKind::Literal(_) => {}
            PatternKind::Identifier { name, .. } => out.push((name.as_str(), &self.span)),
            PatternKind::Tuple(items) => {
                for item in items {
                    item.collect_bound_names(out);
                }
            }
            PatternKind::List {
                prefix,
                rest,
                suffix,
            } => {
                for item in prefix {
                    item.collect_bound_names(out);
                }
                if let Some(rest_pat) = rest {
                    rest_pat.collect_bound_names(out);
                }
                for item in suffix {
                    item.collect_bound_names(out);
                }
            }
            PatternKind::Variant { args, .. } => {
                for arg in args {
                    arg.collect_bound_names(out);
                }
            }
            PatternKind::Or(alts) => {
                if let Some(first) = alts.first() {
                    first.collect_bound_names(out);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum PatternKind {
    Wildcard,
    WildcardTyped(TypeRef),
    Literal(Literal),
    Identifier {
        name: String,
        type_ref: Option<TypeRef>,
    },
    Tuple(Vec<Pattern>),
    List {
        prefix: Vec<Pattern>,
        rest: Option<Box<Pattern>>,
        suffix: Vec<Pattern>,
    },
    Variant {
        enum_path: Option<TypePath>,
        variant: String,
        args: Vec<Pattern>,
    },
    Or(Vec<Pattern>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Visibility {
    #[default]
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDecl {
    pub name: String,
    pub type_ref: TypeRef,
    pub initial: Option<Expr>,
    pub visibility: Visibility,
    pub readonly: bool,
    pub is_static: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Literal {
    Int(i64),
    Number(f64),
    String(String),
    Bool(bool),
    Nil,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ExprKind {
    Literal(Literal),
    StringInterpolation(Vec<InterpolationPart>),
    Variable(String),
    This,
    Super {
        method: String,
    },
    List(Vec<Expr>),
    Tuple(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Lambda {
        params: Vec<Parameter>,
        return_type: Option<TypeRef>,
        body: LambdaBody,
        is_async: bool,
    },
    Match {
        subject: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Unary {
        operator: TokenKind,
        right: Box<Expr>,
    },
    Binary {
        left: Box<Expr>,
        operator: TokenKind,
        right: Box<Expr>,
    },
    TypeTest {
        value: Box<Expr>,
        type_ref: TypeRef,
    },
    TypeApply {
        target: Box<Expr>,
        type_args: Vec<TypeRef>,
    },
    Call {
        callee: Box<Expr>,
        arguments: Vec<Expr>,
    },
    Get {
        object: Box<Expr>,
        name: String,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    Slice {
        object: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
    },
    Await {
        task: Box<Expr>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
    /// 是否可被其他模块访问。普通顶层执行不受此标记影响。
    pub public: bool,
    /// 类成员属性；顶层声明忽略这两个字段。
    pub member_visibility: Visibility,
    pub is_static: bool,
}

impl Stmt {
    pub fn new(kind: StmtKind, span: Span) -> Self {
        Self {
            kind,
            span,
            public: false,
            member_visibility: Visibility::Public,
            is_static: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum StmtKind {
    Let {
        name: String,
        type_ref: Option<TypeRef>,
        value: Expr,
        mutable: bool,
    },
    Destructure {
        pattern: Pattern,
        value: Expr,
        mutable: bool,
    },
    Set {
        target: Expr,
        value: Expr,
    },
    CompoundSet {
        target: Expr,
        operator: TokenKind,
        value: Expr,
    },
    Print(Expr),
    Expression(Expr),
    If {
        condition: Expr,
        then_branch: Vec<Stmt>,
        else_if_branches: Vec<(Expr, Vec<Stmt>)>,
        else_branch: Vec<Stmt>,
    },
    Match {
        subject: Expr,
        arms: Vec<MatchArm>,
    },
    While {
        condition: Expr,
        body: Vec<Stmt>,
    },
    For {
        name: String,
        type_ref: Option<TypeRef>,
        iterable: Expr,
        body: Vec<Stmt>,
    },
    Break,
    Continue,
    Function {
        name: String,
        type_params: Vec<TypeParam>,
        params: Vec<Parameter>,
        return_type: Option<TypeRef>,
        body: Vec<Stmt>,
        is_async: bool,
    },
    Class {
        name: String,
        type_params: Vec<TypeParam>,
        superclass: Option<TypePath>,
        superclass_args: Vec<TypeRef>,
        protocols: Vec<TypePath>,
        protocol_args: Vec<Vec<TypeRef>>,
        fields: Vec<FieldDecl>,
        methods: Vec<Stmt>,
    },
    Enum {
        name: String,
        type_params: Vec<TypeParam>,
        variants: Vec<EnumVariantDecl>,
        methods: Vec<Stmt>,
    },
    Protocol {
        name: String,
        type_params: Vec<TypeParam>,
        fields: Vec<FieldDecl>,
        methods: Vec<Stmt>,
    },
    Import {
        path: String,
        alias: String,
    },
    ImportMembers {
        path: String,
        members: Vec<ImportMember>,
    },
    Try {
        try_branch: Vec<Stmt>,
        error_name: Option<String>,
        catch_branch: Vec<Stmt>,
        finally_branch: Option<Vec<Stmt>>,
    },
    Throw(Expr),
    Return(Option<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportMember {
    pub name: String,
    pub alias: String,
    pub span: Span,
}

impl StmtKind {
    /// 构造具名成员导入语句（`[公] 引「路径」取 成员...；`）。
    pub fn import_members(path: String, members: &[ImportMember]) -> Self {
        Self::ImportMembers {
            path,
            members: members.to_vec(),
        }
    }
}

impl Stmt {
    /// 若本语句为具名成员导入（`[公] 引「路径」取 ...；`），返回路径与成员列表。
    pub fn import_members(&self) -> Option<(&str, Vec<ImportMember>)> {
        let StmtKind::ImportMembers { path, members } = &self.kind else {
            return None;
        };
        Some((path.as_str(), members.clone()))
    }

    /// 若本语句为命名空间导入（`[公] 引「路径」为 别名；`），返回路径与模块别名。
    pub fn namespace_import(&self) -> Option<(&str, &str)> {
        let StmtKind::Import { path, alias } = &self.kind else {
            return None;
        };
        Some((path.as_str(), alias.as_str()))
    }
}
