//! Python 3 Abstract Syntax Tree nodes for `cs-mod-py`.

#[derive(Debug, Clone)]
pub struct Program {
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct Stmt {
    pub line: usize,
    pub kind: StmtKind,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub default: Option<Expr>,
}

#[derive(Debug, Clone, Default)]
pub struct Params {
    pub positional: Vec<Param>,
    pub vararg: Option<String>,
    pub kwarg: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExceptHandler {
    pub exc_type: Option<Expr>,
    pub name: Option<String>,
    pub body: Vec<Stmt>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub enum Target {
    Name(String),
    Attr {
        value: Box<Expr>,
        attr: String,
    },
    Subscript {
        value: Box<Expr>,
        index: Box<Expr>,
    },
    Tuple(Vec<Target>),
    Starred(Box<Target>),
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    Import(Vec<(String, Option<String>)>),
    FromImport {
        module: String,
        names: Vec<(String, Option<String>)>,
        star: bool,
    },
    FuncDef {
        name: String,
        params: Params,
        decorators: Vec<Expr>,
        body: Vec<Stmt>,
    },
    ClassDef {
        name: String,
        bases: Vec<Expr>,
        decorators: Vec<Expr>,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    Assign {
        targets: Vec<Target>,
        value: Expr,
    },
    AugAssign {
        target: Target,
        op: BinOp,
        value: Expr,
    },
    If {
        test: Expr,
        body: Vec<Stmt>,
        elifs: Vec<(Expr, Vec<Stmt>)>,
        orelse: Vec<Stmt>,
    },
    While {
        test: Expr,
        body: Vec<Stmt>,
        orelse: Vec<Stmt>,
    },
    For {
        target: Target,
        iter: Expr,
        body: Vec<Stmt>,
        orelse: Vec<Stmt>,
    },
    Try {
        body: Vec<Stmt>,
        handlers: Vec<ExceptHandler>,
        orelse: Vec<Stmt>,
        finalbody: Vec<Stmt>,
    },
    Raise(Option<Expr>),
    Assert {
        test: Expr,
        msg: Option<Expr>,
    },
    Delete(Vec<Target>),
    Global(Vec<String>),
    Nonlocal(Vec<String>),
    Pass,
    Break,
    Continue,
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub line: usize,
    pub kind: ExprKind,
}

#[derive(Debug, Clone)]
pub enum FStringPart {
    Literal(String),
    Formatted {
        expr: Expr,
        format_spec: Option<String>,
        conversion: Option<char>,
    },
}

#[derive(Debug, Clone)]
pub struct Comprehension {
    pub target: Target,
    pub iter: Expr,
    pub ifs: Vec<Expr>,
}

#[derive(Debug, Clone)]
pub enum CallArg {
    Positional(Expr),
    Starred(Expr),
    Keyword(String, Expr),
    KwStarred(Expr),
}

#[derive(Debug, Clone)]
pub enum SlicePart {
    Index(Expr),
    Slice {
        lower: Option<Box<Expr>>,
        upper: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Pos,
    Neg,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    LShift,
    RShift,
    BitOr,
    BitXor,
    BitAnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoolOp {
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    NotEq,
    Lt,
    LtE,
    Gt,
    GtE,
    In,
    NotIn,
    Is,
    IsNot,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    FString(Vec<FStringPart>),
    Name(String),
    List(Vec<Expr>),
    Tuple(Vec<Expr>),
    Set(Vec<Expr>),
    Dict(Vec<(Expr, Expr)>),
    ListComp {
        elt: Box<Expr>,
        generators: Vec<Comprehension>,
    },
    SetComp {
        elt: Box<Expr>,
        generators: Vec<Comprehension>,
    },
    DictComp {
        key: Box<Expr>,
        value: Box<Expr>,
        generators: Vec<Comprehension>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        left: Box<Expr>,
        op: BinOp,
        right: Box<Expr>,
    },
    BoolOp {
        op: BoolOp,
        values: Vec<Expr>,
    },
    Compare {
        left: Box<Expr>,
        ops: Vec<CmpOp>,
        comparators: Vec<Expr>,
    },
    IfExp {
        test: Box<Expr>,
        body: Box<Expr>,
        orelse: Box<Expr>,
    },
    Lambda {
        params: Params,
        body: Box<Expr>,
    },
    Call {
        func: Box<Expr>,
        args: Vec<CallArg>,
    },
    Attribute {
        value: Box<Expr>,
        attr: String,
    },
    Subscript {
        value: Box<Expr>,
        slice: Box<SlicePart>,
    },
    Named {
        target: String,
        value: Box<Expr>,
    },
    Starred(Box<Expr>),
}

enum DropNode {
    Expr(ExprKind),
    Stmt(StmtKind),
    Target(Target),
}

fn push_expr(stack: &mut Vec<DropNode>, mut expr: Expr) {
    let kind = std::mem::replace(&mut expr.kind, ExprKind::None);
    if !matches!(kind, ExprKind::None) {
        stack.push(DropNode::Expr(kind));
    }
}

fn push_stmt(stack: &mut Vec<DropNode>, mut stmt: Stmt) {
    let kind = std::mem::replace(&mut stmt.kind, StmtKind::Pass);
    if !matches!(kind, StmtKind::Pass) {
        stack.push(DropNode::Stmt(kind));
    }
}

fn push_target(stack: &mut Vec<DropNode>, target: Target) {
    if !matches!(target, Target::Name(_)) {
        stack.push(DropNode::Target(target));
    }
}

fn push_params(stack: &mut Vec<DropNode>, params: Params) {
    for p in params.positional {
        if let Some(d) = p.default {
            push_expr(stack, d);
        }
    }
}

fn push_comprehension(stack: &mut Vec<DropNode>, comp: Comprehension) {
    push_target(stack, comp.target);
    push_expr(stack, comp.iter);
    for cond in comp.ifs {
        push_expr(stack, cond);
    }
}

fn drain_ast(initial: DropNode) {
    let mut stack = vec![initial];
    while let Some(node) = stack.pop() {
        match node {
            DropNode::Expr(kind) => match kind {
                ExprKind::None
                | ExprKind::Bool(_)
                | ExprKind::Int(_)
                | ExprKind::Float(_)
                | ExprKind::Str(_)
                | ExprKind::Name(_) => {}
                ExprKind::FString(parts) => {
                    for part in parts {
                        if let FStringPart::Formatted { expr, .. } = part {
                            push_expr(&mut stack, expr);
                        }
                    }
                }
                ExprKind::List(elts) | ExprKind::Tuple(elts) | ExprKind::Set(elts) => {
                    for e in elts {
                        push_expr(&mut stack, e);
                    }
                }
                ExprKind::Dict(pairs) => {
                    for (k, v) in pairs {
                        push_expr(&mut stack, k);
                        push_expr(&mut stack, v);
                    }
                }
                ExprKind::ListComp { elt, generators } | ExprKind::SetComp { elt, generators } => {
                    push_expr(&mut stack, *elt);
                    for g in generators {
                        push_comprehension(&mut stack, g);
                    }
                }
                ExprKind::DictComp {
                    key,
                    value,
                    generators,
                } => {
                    push_expr(&mut stack, *key);
                    push_expr(&mut stack, *value);
                    for g in generators {
                        push_comprehension(&mut stack, g);
                    }
                }
                ExprKind::Unary { operand, .. } => push_expr(&mut stack, *operand),
                ExprKind::Binary { left, right, .. } => {
                    push_expr(&mut stack, *left);
                    push_expr(&mut stack, *right);
                }
                ExprKind::BoolOp { values, .. } => {
                    for v in values {
                        push_expr(&mut stack, v);
                    }
                }
                ExprKind::Compare {
                    left, comparators, ..
                } => {
                    push_expr(&mut stack, *left);
                    for c in comparators {
                        push_expr(&mut stack, c);
                    }
                }
                ExprKind::IfExp { test, body, orelse } => {
                    push_expr(&mut stack, *test);
                    push_expr(&mut stack, *body);
                    push_expr(&mut stack, *orelse);
                }
                ExprKind::Lambda { params, body } => {
                    push_params(&mut stack, params);
                    push_expr(&mut stack, *body);
                }
                ExprKind::Call { func, args } => {
                    push_expr(&mut stack, *func);
                    for arg in args {
                        match arg {
                            CallArg::Positional(e)
                            | CallArg::Starred(e)
                            | CallArg::Keyword(_, e)
                            | CallArg::KwStarred(e) => push_expr(&mut stack, e),
                        }
                    }
                }
                ExprKind::Attribute { value, .. } => push_expr(&mut stack, *value),
                ExprKind::Subscript { value, slice } => {
                    push_expr(&mut stack, *value);
                    match *slice {
                        SlicePart::Index(e) => push_expr(&mut stack, e),
                        SlicePart::Slice { lower, upper, step } => {
                            if let Some(e) = lower {
                                push_expr(&mut stack, *e);
                            }
                            if let Some(e) = upper {
                                push_expr(&mut stack, *e);
                            }
                            if let Some(e) = step {
                                push_expr(&mut stack, *e);
                            }
                        }
                    }
                }
                ExprKind::Named { value, .. } => push_expr(&mut stack, *value),
                ExprKind::Starred(inner) => push_expr(&mut stack, *inner),
            },
            DropNode::Stmt(kind) => match kind {
                StmtKind::Import(_)
                | StmtKind::FromImport { .. }
                | StmtKind::Global(_)
                | StmtKind::Nonlocal(_)
                | StmtKind::Pass
                | StmtKind::Break
                | StmtKind::Continue => {}
                StmtKind::FuncDef {
                    params,
                    decorators,
                    body,
                    ..
                } => {
                    push_params(&mut stack, params);
                    for d in decorators {
                        push_expr(&mut stack, d);
                    }
                    for s in body {
                        push_stmt(&mut stack, s);
                    }
                }
                StmtKind::ClassDef {
                    bases,
                    decorators,
                    body,
                    ..
                } => {
                    for b in bases {
                        push_expr(&mut stack, b);
                    }
                    for d in decorators {
                        push_expr(&mut stack, d);
                    }
                    for s in body {
                        push_stmt(&mut stack, s);
                    }
                }
                StmtKind::Return(opt) | StmtKind::Raise(opt) => {
                    if let Some(e) = opt {
                        push_expr(&mut stack, e);
                    }
                }
                StmtKind::Assign { targets, value } => {
                    for t in targets {
                        push_target(&mut stack, t);
                    }
                    push_expr(&mut stack, value);
                }
                StmtKind::AugAssign { target, value, .. } => {
                    push_target(&mut stack, target);
                    push_expr(&mut stack, value);
                }
                StmtKind::If {
                    test,
                    body,
                    elifs,
                    orelse,
                } => {
                    push_expr(&mut stack, test);
                    for s in body {
                        push_stmt(&mut stack, s);
                    }
                    for (et, eb) in elifs {
                        push_expr(&mut stack, et);
                        for s in eb {
                            push_stmt(&mut stack, s);
                        }
                    }
                    for s in orelse {
                        push_stmt(&mut stack, s);
                    }
                }
                StmtKind::While { test, body, orelse } => {
                    push_expr(&mut stack, test);
                    for s in body {
                        push_stmt(&mut stack, s);
                    }
                    for s in orelse {
                        push_stmt(&mut stack, s);
                    }
                }
                StmtKind::For {
                    target,
                    iter,
                    body,
                    orelse,
                } => {
                    push_target(&mut stack, target);
                    push_expr(&mut stack, iter);
                    for s in body {
                        push_stmt(&mut stack, s);
                    }
                    for s in orelse {
                        push_stmt(&mut stack, s);
                    }
                }
                StmtKind::Try {
                    body,
                    handlers,
                    orelse,
                    finalbody,
                } => {
                    for s in body {
                        push_stmt(&mut stack, s);
                    }
                    for h in handlers {
                        if let Some(e) = h.exc_type {
                            push_expr(&mut stack, e);
                        }
                        for s in h.body {
                            push_stmt(&mut stack, s);
                        }
                    }
                    for s in orelse {
                        push_stmt(&mut stack, s);
                    }
                    for s in finalbody {
                        push_stmt(&mut stack, s);
                    }
                }
                StmtKind::Assert { test, msg } => {
                    push_expr(&mut stack, test);
                    if let Some(m) = msg {
                        push_expr(&mut stack, m);
                    }
                }
                StmtKind::Delete(targets) => {
                    for t in targets {
                        push_target(&mut stack, t);
                    }
                }
                StmtKind::Expr(e) => push_expr(&mut stack, e),
            },
            DropNode::Target(mut target) => match &mut target {
                Target::Name(_) => {}
                Target::Attr { value, .. } => {
                    let e = std::mem::replace(
                        value.as_mut(),
                        Expr {
                            line: 0,
                            kind: ExprKind::None,
                        },
                    );
                    push_expr(&mut stack, e);
                }
                Target::Subscript { value, index } => {
                    let v = std::mem::replace(
                        value.as_mut(),
                        Expr {
                            line: 0,
                            kind: ExprKind::None,
                        },
                    );
                    let idx = std::mem::replace(
                        index.as_mut(),
                        Expr {
                            line: 0,
                            kind: ExprKind::None,
                        },
                    );
                    push_expr(&mut stack, v);
                    push_expr(&mut stack, idx);
                }
                Target::Tuple(items) => {
                    for t in std::mem::take(items) {
                        push_target(&mut stack, t);
                    }
                }
                Target::Starred(inner) => {
                    let t = std::mem::replace(inner.as_mut(), Target::Name(String::new()));
                    push_target(&mut stack, t);
                }
            },
        }
    }
}

impl Drop for Expr {
    fn drop(&mut self) {
        if matches!(self.kind, ExprKind::None) {
            return;
        }
        let kind = std::mem::replace(&mut self.kind, ExprKind::None);
        drain_ast(DropNode::Expr(kind));
    }
}

impl Drop for Stmt {
    fn drop(&mut self) {
        if matches!(self.kind, StmtKind::Pass) {
            return;
        }
        let kind = std::mem::replace(&mut self.kind, StmtKind::Pass);
        drain_ast(DropNode::Stmt(kind));
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        match self {
            Target::Name(_) => return,
            Target::Attr { value, .. } if matches!(value.kind, ExprKind::None) => return,
            Target::Subscript { value, index }
                if matches!(value.kind, ExprKind::None) && matches!(index.kind, ExprKind::None) =>
            {
                return;
            }
            Target::Tuple(items) if items.is_empty() => return,
            Target::Starred(inner) if matches!(inner.as_ref(), Target::Name(s) if s.is_empty()) => {
                return;
            }
            _ => {}
        }
        let inner = std::mem::replace(self, Target::Name(String::new()));
        drain_ast(DropNode::Target(inner));
    }
}
