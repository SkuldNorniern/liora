use crate::diagnostics::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub u32);

#[derive(Debug, Clone)]
pub struct Script {
    pub id: NodeId,
    pub span: Span,
    pub body: Vec<Statement>,
}

/// An ES module: statements with import and export declarations between them.
#[derive(Debug, Clone)]
pub struct Module {
    pub span: Span,
    pub items: Vec<ModuleItem>,
    /// The `using` declarations among its statements, and whether each is `await using`.
    pub using: Vec<(u32, bool)>,
    /// The `with { key: "value" }` entries of each `export ... from`, by specifier and in source order.
    pub export_attributes: Vec<(String, Vec<(String, String)>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportPhase {
    #[default]
    Evaluation,
    Defer,
    Source,
}

#[derive(Debug, Clone)]
pub enum ModuleItem {
    Statement(Statement),
    Import(ImportDecl),
    Export(ExportDecl),
}

/// `import d, { a as b } from "x"`, `import * as ns from "x"`, `import "x"`.
#[derive(Debug, Clone)]
pub struct ImportDecl {
    pub span: Span,
    pub specifier: String,
    pub default: Option<String>,
    pub namespace: Option<String>,
    /// (imported name, local name).
    pub named: Vec<(String, String)>,
    pub attributes: Vec<(String, String)>,
    pub phase: ImportPhase,
}

#[derive(Debug, Clone)]
pub enum ExportDecl {
    /// `export var|let|const|function|class ...`.
    Declaration(Statement),
    /// `export default function f() {}` / `export default class C {}`:
    /// the declaration's own name is the local binding.
    DefaultDeclaration(Statement),
    /// `export default <expression>`.
    Default(Expression),
    /// `export { a as b }`, or re-exported `from` another module.
    Named { specifiers: Vec<(String, String)>, from: Option<String> },
    /// `export * from "x"` or `export * as ns from "x"`.
    All { from: String, alias: Option<String> },
}

#[derive(Debug, Clone)]
pub enum Statement {
    Block(BlockStmt),
    Labeled(LabeledStmt),
    If(IfStmt),
    With(WithStmt),
    While(WhileStmt),
    DoWhile(DoWhileStmt),
    For(ForStmt),
    ForIn(ForInStmt),
    ForOf(ForOfStmt),
    Return(ReturnStmt),
    Break(BreakStmt),
    Continue(ContinueStmt),
    Expression(ExpressionStmt),
    VarDecl(VarDeclStmt),
    LetDecl(LetDeclStmt),
    ConstDecl(ConstDeclStmt),
    FunctionDecl(FunctionDeclStmt),
    ClassDecl(ClassDeclStmt),
    Throw(ThrowStmt),
    Try(TryStmt),
    Switch(SwitchStmt),
    Empty(EmptyStmt),
    /// The body of a function that is read again when it is first called.
    Later(Box<super::later::LaterBody>),
}

#[derive(Debug, Clone)]
pub struct EmptyStmt {
    pub id: NodeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct LabeledStmt {
    pub id: NodeId,
    pub span: Span,
    pub label: String,
    pub body: Box<Statement>,
}

#[derive(Debug, Clone)]
pub struct ClassDeclStmt {
    pub id: NodeId,
    pub span: Span,
    pub name: String,
    pub superclass: Option<Box<Expression>>,
    pub body: ClassBody,
}

#[derive(Debug, Clone)]
pub struct ClassBody {
    pub span: Span,
    pub members: Vec<ClassMember>,
    pub field_eval: bool,
}

#[derive(Debug, Clone)]
pub struct ClassMember {
    pub span: Span,
    pub key: ClassMemberKey,
    pub kind: ClassMemberKind,
    pub is_static: bool,
}

#[derive(Debug, Clone)]
pub enum ClassMemberKey {
    Ident(String),
    PrivateIdent(String),
    Computed(Box<Expression>),
}

#[derive(Debug, Clone)]
pub enum ClassMemberKind {
    Method(FunctionExprData),
    Get(FunctionExprData),
    Set(FunctionExprData),
    Field(Option<Box<Expression>>),
}

#[derive(Debug, Clone)]
pub struct SwitchStmt {
    pub id: NodeId,
    pub span: Span,
    pub discriminant: Box<Expression>,
    pub cases: Vec<SwitchCase>,
}

#[derive(Debug, Clone)]
pub struct SwitchCase {
    pub span: Span,
    pub test: Option<Box<Expression>>,
    pub body: Vec<Statement>,
}

#[derive(Debug, Clone)]
pub struct TryStmt {
    pub id: NodeId,
    pub span: Span,
    pub body: Box<Statement>,
    pub catch_param: Option<String>,
    pub catch_body: Option<Box<Statement>>,
    pub finally_body: Option<Box<Statement>>,
}

#[derive(Debug, Clone)]
pub struct ThrowStmt {
    pub id: NodeId,
    pub span: Span,
    pub argument: Box<Expression>,
}

#[derive(Debug, Clone)]
pub struct BlockStmt {
    pub id: NodeId,
    pub span: Span,
    pub body: Vec<Statement>,
}

#[derive(Debug, Clone)]
pub struct IfStmt {
    pub id: NodeId,
    pub span: Span,
    pub condition: Box<Expression>,
    pub then_branch: Box<Statement>,
    pub else_branch: Option<Box<Statement>>,
}

#[derive(Debug, Clone)]
pub struct WithStmt {
    pub id: NodeId,
    pub span: Span,
    pub object: Box<Expression>,
    pub body: Box<Statement>,
}

#[derive(Debug, Clone)]
pub struct WhileStmt {
    pub id: NodeId,
    pub span: Span,
    pub condition: Box<Expression>,
    pub body: Box<Statement>,
}

#[derive(Debug, Clone)]
pub struct DoWhileStmt {
    pub id: NodeId,
    pub span: Span,
    pub body: Box<Statement>,
    pub condition: Box<Expression>,
}

#[derive(Debug, Clone)]
pub struct ForStmt {
    pub id: NodeId,
    pub span: Span,
    pub init: Option<Box<Statement>>,
    pub condition: Option<Box<Expression>>,
    pub update: Option<Box<Expression>>,
    pub body: Box<Statement>,
}

#[derive(Debug, Clone)]
pub struct ForInStmt {
    pub id: NodeId,
    pub span: Span,
    /// `for (var a = 0 in o)`: the initializer is evaluated first, as part of `right`.
    pub var_init: bool,
    pub left: ForInOfLeft,
    pub right: Box<Expression>,
    pub body: Box<Statement>,
}

#[derive(Debug, Clone)]
pub struct ForOfStmt {
    pub id: NodeId,
    pub span: Span,
    pub is_await: bool,
    pub left: ForInOfLeft,
    pub right: Box<Expression>,
    pub body: Box<Statement>,
}

#[derive(Debug, Clone)]
pub enum ForInOfLeft {
    VarDecl(String),
    LetDecl(String),
    ConstDecl(String),
    Identifier(String),
    VarBinding(Binding),
    LetBinding(Binding),
    ConstBinding(Binding),
    Pattern(Binding),
}

#[derive(Debug, Clone)]
pub struct ReturnStmt {
    pub id: NodeId,
    pub span: Span,
    pub argument: Option<Box<Expression>>,
}

#[derive(Debug, Clone)]
pub struct BreakStmt {
    pub id: NodeId,
    pub span: Span,
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContinueStmt {
    pub id: NodeId,
    pub span: Span,
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExpressionStmt {
    pub id: NodeId,
    pub span: Span,
    pub expression: Box<Expression>,
}

#[derive(Debug, Clone)]
pub struct VarDeclStmt {
    pub id: NodeId,
    pub span: Span,
    pub declarations: Vec<VarDeclarator>,
}

#[derive(Debug, Clone)]
pub struct LetDeclStmt {
    pub id: NodeId,
    pub span: Span,
    pub declarations: Vec<VarDeclarator>,
}

#[derive(Debug, Clone)]
pub struct ConstDeclStmt {
    pub id: NodeId,
    pub span: Span,
    pub declarations: Vec<VarDeclarator>,
}

#[derive(Debug, Clone)]
pub struct VarDeclarator {
    pub id: NodeId,
    pub span: Span,
    pub binding: Binding,
    pub init: Option<Box<Expression>>,
}

#[derive(Debug, Clone)]
pub enum Binding {
    Ident(String),
    ObjectPattern(Vec<ObjectPatternProp>),
    ArrayPattern(Vec<ArrayPatternElem>),
    /// A member expression target of a destructuring assignment (`[a.b] = ...`);
    /// declarations never have one.
    Target(Box<Expression>),
}

#[derive(Debug, Clone)]
pub enum ObjectPatternTarget {
    Ident(String),
    Expr(Expression),
    Pattern(Box<Binding>),
}

#[derive(Debug, Clone)]
pub struct ObjectPatternProp {
    pub key: String,
    /// `[expr]: target`: the key is computed at run time and `key` is empty.
    pub computed: Option<Box<Expression>>,
    pub target: ObjectPatternTarget,
    pub shorthand: bool,
    pub default_init: Option<Box<Expression>>,
    /// `...target`: the object of the properties not listed before it.
    pub rest: bool,
}

#[derive(Debug, Clone)]
pub struct ArrayPatternElem {
    pub binding: Option<Binding>,
    pub default_init: Option<Box<Expression>>,
    pub rest: bool,
}

impl Binding {
    pub fn names(&self) -> Vec<&str> {
        match self {
            Binding::Ident(n) => vec![n.as_str()],
            Binding::Target(_) => vec![],
            Binding::ObjectPattern(props) => props
                .iter()
                .flat_map(|p| match &p.target {
                    ObjectPatternTarget::Ident(n) => vec![n.as_str()],
                    ObjectPatternTarget::Pattern(b) => b.names(),
                    ObjectPatternTarget::Expr(_) => vec![],
                })
                .collect(),
            Binding::ArrayPattern(elems) => {
                let mut names = Vec::new();
                for elem in elems {
                    if let Some(binding) = &elem.binding {
                        names.extend(binding.names());
                    }
                }
                names
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct FunctionDeclStmt {
    pub id: NodeId,
    pub span: Span,
    pub name: String,
    pub params: Vec<Param>,
    pub body: std::rc::Rc<Statement>,
    pub is_generator: bool,
    pub is_async: bool,
    /// The body contains an arrow function (which needs its `this`).
    pub contains_arrow: bool,
    /// The body, outside functions of its own, has a call that may be a direct `eval`.
    pub has_eval: bool,
    /// The text of the source file this declaration came from (its spans index it).
    pub source: Option<std::rc::Rc<str>>,
    /// A function in a block of sloppy global code that also assigns the global `var` of its name
    /// when the declaration is evaluated (B.3.3.2).
    pub annex_b: bool,
}

#[derive(Debug, Clone)]
pub enum Param {
    Ident(String),
    Default(String, Box<Expression>),
    Rest(String),
    RestPattern(Binding),
    ObjectPattern(Vec<ObjectPatternProp>),
    ArrayPattern(Vec<ArrayPatternElem>),
    ObjectPatternDefault(Vec<ObjectPatternProp>, Box<Expression>),
    ArrayPatternDefault(Vec<ArrayPatternElem>, Box<Expression>),
}

impl Param {
    pub fn name(&self) -> &str {
        match self {
            Param::Ident(n) | Param::Default(n, _) | Param::Rest(n) => n,
            Param::RestPattern(_)
            | Param::ObjectPattern(_)
            | Param::ArrayPattern(_)
            | Param::ObjectPatternDefault(_, _)
            | Param::ArrayPatternDefault(_, _) => "",
        }
    }

    pub fn is_rest(&self) -> bool {
        matches!(self, Param::Rest(_) | Param::RestPattern(_))
    }

    pub fn as_binding(&self, index: usize) -> Option<(String, crate::frontend::ast::Binding)> {
        match self {
            Param::RestPattern(binding) => {
                let synthetic = format!("__param_{}__", index);
                Some((synthetic, binding.clone()))
            }
            Param::ObjectPattern(props) => {
                let synthetic = format!("__param_{}__", index);
                Some((
                    synthetic,
                    crate::frontend::ast::Binding::ObjectPattern(props.clone()),
                ))
            }
            Param::ArrayPattern(elems) => {
                let synthetic = format!("__param_{}__", index);
                Some((
                    synthetic,
                    crate::frontend::ast::Binding::ArrayPattern(elems.clone()),
                ))
            }
            Param::ObjectPatternDefault(props, _) => {
                let synthetic = format!("__param_{}__", index);
                Some((
                    synthetic,
                    crate::frontend::ast::Binding::ObjectPattern(props.clone()),
                ))
            }
            Param::ArrayPatternDefault(elems, _) => {
                let synthetic = format!("__param_{}__", index);
                Some((
                    synthetic,
                    crate::frontend::ast::Binding::ArrayPattern(elems.clone()),
                ))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Expression {
    Literal(LiteralExpr),
    This(ThisExpr),
    Identifier(IdentifierExpr),
    Binary(BinaryExpr),
    Unary(UnaryExpr),
    Call(CallExpr),
    Assign(AssignExpr),
    Conditional(ConditionalExpr),
    ObjectLiteral(ObjectLiteralExpr),
    ArrayLiteral(ArrayLiteralExpr),
    Member(MemberExpr),
    FunctionExpr(FunctionExprData),
    ArrowFunction(ArrowFunctionExpr),
    PrefixIncrement(PostfixExpr),
    PrefixDecrement(PostfixExpr),
    PostfixIncrement(PostfixExpr),
    PostfixDecrement(PostfixExpr),
    New(NewExpr),
    ClassExpr(ClassExprData),
    LogicalAssign(LogicalAssignExpr),
    /// In `a.b += c`, which is kept as `a.b = <target> + c`: what `a.b` holds. The object and the
    /// key are those of the assignment, evaluated once.
    Target(TargetExpr),
    Super(SuperExpr),
    NewTarget(NewTargetExpr),
    Yield(YieldExpr),
    Await(AwaitExpr),
}

#[derive(Debug, Clone)]
pub struct SuperExpr {
    pub id: NodeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct NewTargetExpr {
    pub id: NodeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct YieldExpr {
    pub id: NodeId,
    pub span: Span,
    pub argument: Option<Box<Expression>>,
    pub delegate: bool,
}

#[derive(Debug, Clone)]
pub struct AwaitExpr {
    pub id: NodeId,
    pub span: Span,
    pub argument: Box<Expression>,
}

#[derive(Debug, Clone)]
pub struct ClassExprData {
    pub id: NodeId,
    pub span: Span,
    pub name: Option<String>,
    /// The name came from the binding the class is assigned to, which the class body does not see.
    pub inferred_name: bool,
    pub superclass: Option<Box<Expression>>,
    pub body: ClassBody,
}

#[derive(Debug, Clone)]
pub struct NewExpr {
    pub id: NodeId,
    pub span: Span,
    pub callee: Box<Expression>,
    pub args: Vec<CallArg>,
}

#[derive(Debug, Clone)]
pub struct PostfixExpr {
    pub id: NodeId,
    pub span: Span,
    pub argument: Box<Expression>,
}

#[derive(Debug, Clone)]
pub struct FunctionExprData {
    pub id: NodeId,
    pub span: Span,
    pub name: Option<String>,
    pub params: Vec<Param>,
    pub body: std::rc::Rc<Statement>,
    pub is_generator: bool,
    pub is_async: bool,
    /// `name` came from what the function was assigned to, not from the
    /// source; such a name is not bound inside the function.
    pub inferred_name: bool,
    /// The body contains an arrow function (which needs its `this`).
    pub contains_arrow: bool,
    /// The body, outside functions of its own, has a call that may be a direct `eval`.
    pub has_eval: bool,
    /// An arrow function: `this` is the enclosing function's.
    pub is_arrow: bool,
    /// A method, getter or setter: it cannot be constructed.
    pub is_method: bool,
    /// A class constructor, which has a home object for `super`.
    pub class_ctor: bool,
    /// The text of the source file this function came from (its spans index it).
    pub source: Option<std::rc::Rc<str>>,
}

#[derive(Debug, Clone)]
pub struct ArrowFunctionExpr {
    pub id: NodeId,
    pub span: Span,
    pub params: Vec<Param>,
    pub body: ArrowBody,
    pub is_async: bool,
    pub name: Option<String>,
    pub has_eval: bool,
    /// The text of the source file this arrow came from (its spans index it).
    pub source: Option<std::rc::Rc<str>>,
}

/// The `#name` a private name key stands for.
pub fn private_source_name(key: &str) -> &str {
    match key.strip_prefix("__liora_").filter(|own| own.starts_with('#')) {
        Some(own) => own.split('@').next().unwrap_or(own),
        None => key,
    }
}

/// Gives an anonymous function, arrow or class expression the name it is
/// bound to (NamedEvaluation). Named expressions and other expressions are
/// left alone.
pub fn name_anonymous_function(expr: &mut Expression, name: &str) {
    match expr {
        Expression::FunctionExpr(f) if f.name.is_none() => {
            f.name = Some(name.to_string());
            f.inferred_name = true;
        }
        Expression::ClassExpr(c) if c.name.is_none() => {
            c.name = Some(name.to_string());
            c.inferred_name = true;
        }
        Expression::ArrowFunction(a) if a.name.is_none() => a.name = Some(name.to_string()),
        _ => {}
    }
}

#[derive(Debug, Clone)]
pub enum ArrowBody {
    Expression(Box<Expression>),
    Block(std::rc::Rc<Statement>),
}

impl ArrowBody {
    /// As a function's body: an expression is what it returns.
    pub fn into_block(self, span: Span) -> std::rc::Rc<Statement> {
        match self {
            ArrowBody::Block(block) => block,
            ArrowBody::Expression(value) => std::rc::Rc::new(Statement::Block(BlockStmt {
                id: NodeId(0),
                span,
                body: vec![Statement::Return(ReturnStmt { id: NodeId(0), span: value.span(), argument: Some(value) })],
            })),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ObjectLiteralExpr {
    pub id: NodeId,
    pub span: Span,
    pub properties: Vec<ObjectPropertyOrSpread>,
}

#[derive(Debug, Clone)]
pub enum ObjectPropertyOrSpread {
    Property(ObjectProperty),
    Spread(Expression),
}

#[derive(Debug, Clone)]
pub struct ObjectProperty {
    pub key: ObjectPropertyKey,
    pub value: Expression,
    pub kind: ObjectPropertyKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectPropertyKind {
    Data,
    Get,
    Set,
}

#[derive(Debug, Clone)]
pub enum ObjectPropertyKey {
    Static(String),
    Computed(Expression),
}

#[derive(Debug, Clone)]
pub enum ArrayElement {
    Expr(Expression),
    Hole,
    Spread(Expression),
}

#[derive(Debug, Clone)]
pub struct ArrayLiteralExpr {
    pub id: NodeId,
    pub span: Span,
    pub elements: Vec<ArrayElement>,
}

#[derive(Debug, Clone)]
pub struct MemberExpr {
    pub id: NodeId,
    pub span: Span,
    pub object: Box<Expression>,
    pub property: MemberProperty,
    pub optional: bool,
}

#[derive(Debug, Clone)]
pub enum MemberProperty {
    Identifier(String),
    Expression(Box<Expression>),
}

#[derive(Debug, Clone)]
pub struct ThisExpr {
    pub id: NodeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct LiteralExpr {
    pub id: NodeId,
    pub span: Span,
    pub value: LiteralValue,
    /// A number or string written with a legacy octal form, which strict code forbids.
    pub legacy_octal: bool,
}

#[derive(Debug, Clone)]
pub enum LiteralValue {
    Null,
    True,
    False,
    Number(f64),
    Int(i64),
    BigInt(String),
    String(String),
    RegExp { pattern: String, flags: String },
}

#[derive(Debug, Clone)]
pub struct IdentifierExpr {
    pub id: NodeId,
    pub span: Span,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct BinaryExpr {
    pub id: NodeId,
    pub span: Span,
    pub op: BinaryOp,
    pub left: Box<Expression>,
    pub right: Box<Expression>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Comma,
    Add,
    /// Joins a template's parts: the right side converts to a string.
    Concat,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    Lte,
    Gt,
    Gte,
    LogicalAnd,
    LogicalOr,
    NullishCoalescing,
    LeftShift,
    RightShift,
    UnsignedRightShift,
    BitwiseAnd,
    BitwiseOr,
    BitwiseXor,
    Instanceof,
    In,
}

#[derive(Debug, Clone)]
pub struct UnaryExpr {
    pub id: NodeId,
    pub span: Span,
    pub op: UnaryOp,
    pub argument: Box<Expression>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Minus,
    Plus,
    LogicalNot,
    BitwiseNot,
    Typeof,
    Delete,
    Void,
    /// `ToNumeric(x) + 1` and `- 1`, for the update expressions lowered as assignments; not parsed.
    Increment,
    Decrement,
}

#[derive(Debug, Clone)]
pub enum CallArg {
    Expr(Expression),
    Spread(Expression),
}

#[derive(Debug, Clone)]
pub struct CallExpr {
    pub id: NodeId,
    pub span: Span,
    pub callee: Box<Expression>,
    pub args: Vec<CallArg>,
    /// `callee?.(args)`
    pub optional: bool,
}

#[derive(Debug, Clone)]
pub struct TargetExpr {
    pub id: NodeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct AssignExpr {
    pub id: NodeId,
    pub span: Span,
    pub left: Box<Expression>,
    pub right: Box<Expression>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalAssignOp {
    Or,
    And,
    Nullish,
}

#[derive(Debug, Clone)]
pub struct LogicalAssignExpr {
    pub id: NodeId,
    pub span: Span,
    pub op: LogicalAssignOp,
    pub left: Box<Expression>,
    pub right: Box<Expression>,
}

#[derive(Debug, Clone)]
pub struct ConditionalExpr {
    pub id: NodeId,
    pub span: Span,
    pub condition: Box<Expression>,
    pub then_expr: Box<Expression>,
    pub else_expr: Box<Expression>,
}

impl Script {
    pub fn span(&self) -> Span {
        self.span
    }
}

impl Statement {
    pub fn span(&self) -> Span {
        match self {
            Statement::Block(s) => s.span,
            Statement::Labeled(s) => s.span,
            Statement::If(s) => s.span,
            Statement::With(s) => s.span,
            Statement::While(s) => s.span,
            Statement::DoWhile(s) => s.span,
            Statement::For(s) => s.span,
            Statement::Return(s) => s.span,
            Statement::Break(s) => s.span,
            Statement::Continue(s) => s.span,
            Statement::Expression(s) => s.span,
            Statement::VarDecl(s) => s.span,
            Statement::LetDecl(s) => s.span,
            Statement::ConstDecl(s) => s.span,
            Statement::FunctionDecl(s) => s.span,
            Statement::ClassDecl(s) => s.span,
            Statement::Throw(s) => s.span,
            Statement::Try(s) => s.span,
            Statement::Switch(s) => s.span,
            Statement::ForIn(s) => s.span,
            Statement::ForOf(s) => s.span,
            Statement::Empty(s) => s.span,
            Statement::Later(s) => s.span,
        }
    }
}

impl Expression {
    pub fn span(&self) -> Span {
        match self {
            Expression::Literal(e) => e.span,
            Expression::This(e) => e.span,
            Expression::Identifier(e) => e.span,
            Expression::Binary(e) => e.span,
            Expression::Unary(e) => e.span,
            Expression::Call(e) => e.span,
            Expression::Assign(e) => e.span,
            Expression::Conditional(e) => e.span,
            Expression::ObjectLiteral(e) => e.span,
            Expression::ArrayLiteral(e) => e.span,
            Expression::Member(e) => e.span,
            Expression::FunctionExpr(e) => e.span,
            Expression::ArrowFunction(e) => e.span,
            Expression::PrefixIncrement(e)
            | Expression::PrefixDecrement(e)
            | Expression::PostfixIncrement(e)
            | Expression::PostfixDecrement(e) => e.span,
            Expression::New(e) => e.span,
            Expression::ClassExpr(e) => e.span,
            Expression::LogicalAssign(e) => e.span,
            Expression::Target(e) => e.span,
            Expression::Super(e) => e.span,
            Expression::NewTarget(e) => e.span,
            Expression::Yield(e) => e.span,
            Expression::Await(e) => e.span,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_equality() {
        assert_eq!(NodeId(0), NodeId(0));
        assert_ne!(NodeId(0), NodeId(1));
    }

    #[test]
    fn literal_value_variants() {
        let _ = LiteralValue::Int(42);
        let _ = LiteralValue::Number(3.14);
        let _ = LiteralValue::String("hi".to_string());
    }
}
