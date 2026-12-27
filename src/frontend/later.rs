//! Function bodies that are read again when the function is first called.
//!
//! Most functions of a page's scripts never run. The parser reads such a body once, for its
//! errors and for the names it takes from outside, and keeps only that: the tree of a large script
//! takes some thirty times the room of its text. `ir::lower::compile_later` reads it again.

use super::ast::*;
use super::early_errors::{self, EarlyError};
use crate::diagnostics::{Position, Span};
use crate::fast_hash::HashSet;
use crate::runtime::JsStr;
use crate::runtime::heap::shapes;

/// The names arrow functions take `this` and `new.target` by.
pub const THIS_NAME: &str = "%this";
pub const NEW_TARGET_NAME: &str = "%newtarget";

/// How a function's text is read again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaterKind {
    /// It starts like an expression: `function`, `async`, or an arrow function's parameters.
    Expression,
    /// It starts with a method's parameter list.
    Method,
    /// Like `Method`, in a class: strict code.
    ClassMethod,
}

/// Where and as what the parser finds a function again.
#[derive(Debug, Clone, Copy)]
pub struct LaterText {
    pub at: Position,
    pub end: u32,
    pub kind: LaterKind,
    pub is_generator: bool,
    pub is_async: bool,
    /// `yield` and `await` are operators around the function.
    pub in_generator: bool,
    pub in_async: bool,
    pub in_module: bool,
    /// The first node id to give out.
    pub id: u32,
}

/// What is kept of a body.
#[derive(Debug, Clone)]
pub struct LaterBody {
    pub span: Span,
    pub text: LaterText,
    /// The body starts with `"use strict"`, and whether the source wrote it.
    pub strict: bool,
    pub written_strict: bool,
    /// Parameters the body declares again with `let`, `const` or `class`.
    pub clashes: Box<[String]>,
    /// Its early errors as sloppy and as strict code, if any.
    pub errors: Option<Box<[Vec<EarlyError>; 2]>>,
    /// The names it uses that it does not declare itself; there may be more than it needs.
    pub free: Box<[JsStr]>,
}

/// The names a function takes from outside, or `None` when its code must be compiled together
/// with what is around it: it uses `eval`, `with`, `super` or private names.
pub fn free_names(own_name: Option<&str>, params: &[Param], body: &Statement, is_arrow: bool) -> Option<Box<[JsStr]>> {
    let mut walk = Walk::default();
    walk.function(own_name, params, FunctionPart::Block(body), is_arrow);
    if walk.tied {
        return None;
    }
    let mut names: Vec<&str> = walk.free.into_iter().collect();
    names.sort_unstable();
    Some(names.into_iter().map(shapes::name).collect())
}

/// Drops `body`, unless it has to be compiled together with what is around it.
pub fn drop_body(own_name: Option<&str>, params: &[Param], body: Statement, is_arrow: bool, text: LaterText) -> Statement {
    let Some(free) = free_names(own_name, params, &body, is_arrow) else { return body };
    let (strict, written_strict) = early_errors::body_strictness(&body);
    let clashes = early_errors::clashes(params, &body);
    let sloppy = if strict { Vec::new() } else { early_errors::check_body(&body, false) };
    let errors = [sloppy, early_errors::check_body(&body, true)];
    let errors = errors.iter().any(|errors| !errors.is_empty()).then(|| Box::new(errors));
    Statement::Later(Box::new(LaterBody { span: body.span(), text, strict, written_strict, clashes, errors, free }))
}

enum FunctionPart<'a> {
    Block(&'a Statement),
    Expression(&'a Expression),
}

/// Looks for the names of one function. What is declared where follows the order in which the
/// compiler makes local slots; where that is not certain, a name counts as free.
#[derive(Default)]
struct Walk<'a> {
    scopes: Vec<HashSet<&'a str>>,
    /// Where the scopes of the function being walked start: names free in it are looked for
    /// below that when it ends.
    free: HashSet<&'a str>,
    tied: bool,
}

impl<'a> Walk<'a> {
    fn uses(&mut self, name: &'a str) {
        if name == "eval" {
            self.tied = true;
        }
        if !self.free.contains(name) && !self.scopes.iter().any(|scope| scope.contains(name)) {
            self.free.insert(name);
        }
    }

    fn within(&mut self, names: impl IntoIterator<Item = &'a str>, walk: impl FnOnce(&mut Self)) {
        self.scopes.push(names.into_iter().collect());
        walk(self);
        self.scopes.pop();
    }

    fn function(&mut self, own_name: Option<&'a str>, params: &'a [Param], body: FunctionPart<'a>, is_arrow: bool) {
        let mut declared: HashSet<&'a str> = own_name.into_iter().collect();
        if !is_arrow {
            declared.extend(["arguments", THIS_NAME, NEW_TARGET_NAME]);
        }
        for param in params {
            param_names(param, &mut declared);
        }
        if let FunctionPart::Block(Statement::Later(later)) = body {
            // Its own declarations are off already.
            self.within(declared, |walk| {
                params.iter().for_each(|param| walk.param(param));
                later.free.iter().for_each(|name| walk.uses(name));
            });
            return;
        }
        if let FunctionPart::Block(body) = body {
            var_names(body, &mut declared);
        }
        self.within(declared, |walk| {
            params.iter().for_each(|param| walk.param(param));
            match body {
                FunctionPart::Block(Statement::Block(block)) => {
                    let mut names = lexical_names(&block.body);
                    names.extend(block.body.iter().filter_map(|statement| match statement {
                        Statement::FunctionDecl(f) => Some(f.name.as_str()),
                        _ => None,
                    }));
                    walk.within(names, |walk| walk.statements(&block.body));
                }
                FunctionPart::Block(body) => walk.statement(body),
                FunctionPart::Expression(body) => walk.expression(body),
            }
        });
    }

    fn function_data(&mut self, f: &'a FunctionExprData) {
        let own = f.name.as_deref().filter(|_| !f.inferred_name);
        self.function(own, &f.params, FunctionPart::Block(&f.body), f.is_arrow);
    }

    fn param(&mut self, param: &'a Param) {
        match param {
            Param::Ident(_) | Param::Rest(_) => {}
            Param::Default(_, value) => self.expression(value),
            Param::RestPattern(binding) => self.binding(binding, false),
            Param::ObjectPattern(props) => self.object_pattern(props, false),
            Param::ArrayPattern(elements) => self.array_pattern(elements, false),
            Param::ObjectPatternDefault(props, value) => {
                self.expression(value);
                self.object_pattern(props, false);
            }
            Param::ArrayPatternDefault(elements, value) => {
                self.expression(value);
                self.array_pattern(elements, false);
            }
        }
    }

    /// `assigns`: the names in it are variables written to, not declarations.
    fn binding(&mut self, binding: &'a Binding, assigns: bool) {
        match binding {
            Binding::Ident(name) => {
                if assigns {
                    self.uses(name);
                }
            }
            Binding::ObjectPattern(props) => self.object_pattern(props, assigns),
            Binding::ArrayPattern(elements) => self.array_pattern(elements, assigns),
            Binding::Target(target) => self.expression(target),
        }
    }

    fn object_pattern(&mut self, props: &'a [ObjectPatternProp], assigns: bool) {
        for prop in props {
            if let Some(key) = &prop.computed {
                self.expression(key);
            }
            match &prop.target {
                ObjectPatternTarget::Ident(name) => {
                    if assigns {
                        self.uses(name);
                    }
                }
                ObjectPatternTarget::Expr(target) => self.expression(target),
                ObjectPatternTarget::Pattern(inner) => self.binding(inner, assigns),
            }
            if let Some(value) = &prop.default_init {
                self.expression(value);
            }
        }
    }

    fn array_pattern(&mut self, elements: &'a [ArrayPatternElem], assigns: bool) {
        for element in elements {
            if let Some(binding) = &element.binding {
                self.binding(binding, assigns);
            }
            if let Some(value) = &element.default_init {
                self.expression(value);
            }
        }
    }

    fn statements(&mut self, statements: &'a [Statement]) {
        statements.iter().for_each(|statement| self.statement(statement));
    }

    fn loop_left(&mut self, left: &'a ForInOfLeft) {
        match left {
            // `var x` is the function's, wherever it stands.
            ForInOfLeft::VarDecl(_) | ForInOfLeft::LetDecl(_) | ForInOfLeft::ConstDecl(_) => {}
            ForInOfLeft::Identifier(name) => self.uses(name),
            ForInOfLeft::VarBinding(binding) | ForInOfLeft::LetBinding(binding) | ForInOfLeft::ConstBinding(binding) => self.binding(binding, false),
            ForInOfLeft::Pattern(binding) => self.binding(binding, true),
        }
    }

    fn statement(&mut self, statement: &'a Statement) {
        if crate::runtime::stack::is_low() {
            // Whoever compiles this says so.
            self.tied = true;
        }
        if self.tied {
            return;
        }
        match statement {
            Statement::Block(block) => self.within(lexical_names(&block.body), |walk| walk.statements(&block.body)),
            Statement::Labeled(s) => self.statement(&s.body),
            Statement::If(s) => {
                self.expression(&s.condition);
                self.statement(&s.then_branch);
                s.else_branch.iter().for_each(|branch| self.statement(branch));
            }
            Statement::With(_) => self.tied = true,
            Statement::While(s) => {
                self.expression(&s.condition);
                self.statement(&s.body);
            }
            Statement::DoWhile(s) => {
                self.statement(&s.body);
                self.expression(&s.condition);
            }
            Statement::For(s) => {
                let names = s.init.as_deref().map(|init| lexical_names(std::slice::from_ref(init))).unwrap_or_default();
                self.within(names, |walk| {
                    s.init.iter().for_each(|init| walk.statement(init));
                    s.condition.iter().chain(&s.update).for_each(|part| walk.expression(part));
                    walk.statement(&s.body);
                });
            }
            Statement::ForIn(ForInStmt { left, right, body, .. }) | Statement::ForOf(ForOfStmt { left, right, body, .. }) => {
                let mut names = HashSet::default();
                match left {
                    ForInOfLeft::LetDecl(name) | ForInOfLeft::ConstDecl(name) => {
                        names.insert(name.as_str());
                    }
                    ForInOfLeft::LetBinding(binding) | ForInOfLeft::ConstBinding(binding) => names.extend(binding.names()),
                    _ => {}
                }
                self.within(names, |walk| {
                    walk.loop_left(left);
                    walk.expression(right);
                    walk.statement(body);
                });
            }
            Statement::Return(s) => s.argument.iter().for_each(|value| self.expression(value)),
            Statement::Break(_) | Statement::Continue(_) | Statement::Empty(_) => {}
            Statement::Expression(s) => self.expression(&s.expression),
            Statement::VarDecl(VarDeclStmt { declarations, .. })
            | Statement::LetDecl(LetDeclStmt { declarations, .. })
            | Statement::ConstDecl(ConstDeclStmt { declarations, .. }) => {
                for declaration in declarations {
                    self.binding(&declaration.binding, false);
                    declaration.init.iter().for_each(|value| self.expression(value));
                }
            }
            Statement::FunctionDecl(f) => {
                // In a block it may be the outer variable of that name until the block runs.
                self.uses(&f.name);
                self.function(None, &f.params, FunctionPart::Block(&f.body), false);
            }
            Statement::ClassDecl(class) => self.class(Some(&class.name), class.superclass.as_deref(), &class.body),
            Statement::Throw(s) => self.expression(&s.argument),
            Statement::Try(s) => {
                self.statement(&s.body);
                self.within(s.catch_param.as_deref(), |walk| s.catch_body.iter().for_each(|body| walk.statement(body)));
                s.finally_body.iter().for_each(|body| self.statement(body));
            }
            Statement::Switch(s) => {
                self.expression(&s.discriminant);
                let names: HashSet<&str> = s.cases.iter().flat_map(|case| lexical_names(&case.body)).collect();
                self.within(names, |walk| {
                    for case in &s.cases {
                        case.test.iter().for_each(|test| walk.expression(test));
                        walk.statements(&case.body);
                    }
                });
            }
            Statement::Later(_) => self.tied = true,
        }
    }

    fn class(&mut self, name: Option<&'a str>, superclass: Option<&'a Expression>, body: &'a ClassBody) {
        superclass.into_iter().for_each(|parent| self.expression(parent));
        // A declared class is a name of its block; an expression's name is seen inside only, and
        // counts as free, as it may not be the source's own.
        name.into_iter().for_each(|name| self.uses(name));
        for member in &body.members {
            match &member.key {
                ClassMemberKey::Ident(_) => {}
                ClassMemberKey::PrivateIdent(_) => self.tied = true,
                ClassMemberKey::Computed(key) => self.expression(key),
            }
            match &member.kind {
                ClassMemberKind::Method(f) | ClassMemberKind::Get(f) | ClassMemberKind::Set(f) => self.function_data(f),
                ClassMemberKind::Field(value) => value.iter().for_each(|value| self.expression(value)),
            }
        }
    }

    fn arguments(&mut self, arguments: &'a [CallArg]) {
        for argument in arguments {
            match argument {
                CallArg::Expr(value) | CallArg::Spread(value) => self.expression(value),
            }
        }
    }

    fn expression(&mut self, expression: &'a Expression) {
        if crate::runtime::stack::is_low() {
            self.tied = true;
        }
        if self.tied {
            return;
        }
        match expression {
            Expression::Literal(_) | Expression::Target(_) => {}
            Expression::This(_) => self.uses(THIS_NAME),
            Expression::NewTarget(_) => self.uses(NEW_TARGET_NAME),
            Expression::Identifier(e) => self.uses(&e.name),
            Expression::Binary(e) => {
                if matches!(&*e.left, Expression::Literal(LiteralExpr { value: LiteralValue::String(name), .. }) if name.starts_with("__liora_#")) {
                    self.tied = true;
                }
                self.expression(&e.left);
                self.expression(&e.right);
            }
            Expression::Unary(e) => self.expression(&e.argument),
            Expression::Call(e) => {
                self.expression(&e.callee);
                self.arguments(&e.args);
            }
            Expression::New(e) => {
                self.expression(&e.callee);
                self.arguments(&e.args);
            }
            Expression::Assign(e) => {
                self.expression(&e.left);
                self.expression(&e.right);
            }
            Expression::LogicalAssign(e) => {
                self.expression(&e.left);
                self.expression(&e.right);
            }
            Expression::Conditional(e) => {
                self.expression(&e.condition);
                self.expression(&e.then_expr);
                self.expression(&e.else_expr);
            }
            Expression::ObjectLiteral(e) => {
                for property in &e.properties {
                    match property {
                        ObjectPropertyOrSpread::Property(property) => {
                            if let ObjectPropertyKey::Computed(key) = &property.key {
                                self.expression(key);
                            }
                            self.expression(&property.value);
                        }
                        ObjectPropertyOrSpread::Spread(value) => self.expression(value),
                    }
                }
            }
            Expression::ArrayLiteral(e) => {
                for element in &e.elements {
                    match element {
                        ArrayElement::Expr(value) | ArrayElement::Spread(value) => self.expression(value),
                        ArrayElement::Hole => {}
                    }
                }
            }
            Expression::Member(e) => {
                self.expression(&e.object);
                match &e.property {
                    MemberProperty::Identifier(name) => self.tied |= name.starts_with("__liora_#"),
                    MemberProperty::Expression(key) => self.expression(key),
                }
            }
            Expression::FunctionExpr(f) => self.function_data(f),
            Expression::ArrowFunction(f) => {
                let body = match &f.body {
                    ArrowBody::Expression(body) => FunctionPart::Expression(body),
                    ArrowBody::Block(body) => FunctionPart::Block(body),
                };
                self.function(None, &f.params, body, true);
            }
            Expression::PrefixIncrement(e) | Expression::PrefixDecrement(e) | Expression::PostfixIncrement(e) | Expression::PostfixDecrement(e) => {
                self.expression(&e.argument);
            }
            Expression::ClassExpr(e) => self.class(e.name.as_deref(), e.superclass.as_deref(), &e.body),
            Expression::Super(_) => self.tied = true,
            Expression::Yield(e) => e.argument.iter().for_each(|value| self.expression(value)),
            Expression::Await(e) => self.expression(&e.argument),
        }
    }
}

fn param_names<'a>(param: &'a Param, names: &mut HashSet<&'a str>) {
    match param {
        Param::Ident(name) | Param::Default(name, _) | Param::Rest(name) => {
            names.insert(name);
        }
        Param::RestPattern(binding) => names.extend(binding.names()),
        Param::ObjectPattern(props) | Param::ObjectPatternDefault(props, _) => props.iter().for_each(|prop| pattern_names(prop, names)),
        Param::ArrayPattern(elements) | Param::ArrayPatternDefault(elements, _) => {
            elements.iter().filter_map(|element| element.binding.as_ref()).for_each(|binding| names.extend(binding.names()));
        }
    }
}

fn pattern_names<'a>(prop: &'a ObjectPatternProp, names: &mut HashSet<&'a str>) {
    match &prop.target {
        ObjectPatternTarget::Ident(name) => {
            names.insert(name);
        }
        ObjectPatternTarget::Pattern(binding) => names.extend(binding.names()),
        ObjectPatternTarget::Expr(_) => {}
    }
}

/// What statements declare for their block with `let`, `const` and `class`.
fn lexical_names(statements: &[Statement]) -> HashSet<&str> {
    let mut names = HashSet::default();
    for statement in statements {
        match statement {
            Statement::LetDecl(LetDeclStmt { declarations, .. }) | Statement::ConstDecl(ConstDeclStmt { declarations, .. }) => {
                declarations.iter().for_each(|declaration| names.extend(declaration.binding.names()));
            }
            Statement::ClassDecl(class) => {
                names.insert(class.name.as_str());
            }
            _ => {}
        }
    }
    names
}

/// The `var` names of a function's body.
fn var_names<'a>(statement: &'a Statement, names: &mut HashSet<&'a str>) {
    match statement {
        Statement::VarDecl(s) => s.declarations.iter().for_each(|declaration| names.extend(declaration.binding.names())),
        Statement::Block(s) => s.body.iter().for_each(|statement| var_names(statement, names)),
        Statement::Labeled(s) => var_names(&s.body, names),
        Statement::If(s) => {
            var_names(&s.then_branch, names);
            s.else_branch.iter().for_each(|branch| var_names(branch, names));
        }
        Statement::While(s) => var_names(&s.body, names),
        Statement::DoWhile(s) => var_names(&s.body, names),
        Statement::For(s) => {
            s.init.iter().for_each(|init| var_names(init, names));
            var_names(&s.body, names);
        }
        Statement::ForIn(ForInStmt { left, body, .. }) | Statement::ForOf(ForOfStmt { left, body, .. }) => {
            match left {
                ForInOfLeft::VarDecl(name) => {
                    names.insert(name);
                }
                ForInOfLeft::VarBinding(binding) => names.extend(binding.names()),
                _ => {}
            }
            var_names(body, names);
        }
        Statement::Try(s) => {
            var_names(&s.body, names);
            s.catch_body.iter().chain(&s.finally_body).for_each(|body| var_names(body, names));
        }
        Statement::Switch(s) => s.cases.iter().flat_map(|case| &case.body).for_each(|statement| var_names(statement, names)),
        _ => {}
    }
}
