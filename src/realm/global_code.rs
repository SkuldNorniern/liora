//! Turns a classic script's top-level declarations into global object
//! properties.
//!
//! A realm runs each script inside a wrapper function, where `var` and
//! function declarations would stay local to that one script. Here they
//! become assignments instead: `var a = 1` is `a = 1` and
//! `function f() {}` is `f = function f() {}`, hoisted. The names are
//! reported so the realm can define them before the script runs. Every
//! other read or write of such a name is then unbound in the wrapper and
//! goes to the global object, so scripts, and functions from earlier
//! scripts, all see one binding.
//!
//! Destructuring declarations keep their form, with each name a target to assign to.
//!
//! Not converted, and so still local to the script: functions declared inside blocks.

use crate::diagnostics::Span;
use crate::frontend::ast::{
    AssignExpr, BinaryExpr, BinaryOp, Binding, BlockStmt, ClassDeclStmt, ClassExprData, EmptyStmt, Expression, ExpressionStmt, ForInOfLeft,
    FunctionDeclStmt, FunctionExprData, IdentifierExpr, NodeId, ObjectPatternTarget, Statement, VarDeclStmt, VarDeclarator,
};

/// Node ids for synthetic nodes, clear of the parser's (sequential) and the
/// lowering's synthetic constructor ids (bit 30).
const SYNTHETIC: u32 = 1 << 31;

pub struct GlobalCode {
    /// Names the script declares at the top level, in source order.
    pub names: Vec<String>,
    next_id: u32,
}

impl GlobalCode {
    /// Rewrites `body`, the statements of one script, in place.
    pub fn rewrite(body: &mut Vec<Statement>) -> Self {
        let mut code = Self {
            names: Vec::new(),
            next_id: SYNTHETIC,
        };
        let mut hoisted = Vec::new();
        let mut rest = Vec::with_capacity(body.len());
        for statement in body.drain(..) {
            match statement {
                Statement::FunctionDecl(function) => {
                    code.declare(&function.name);
                    hoisted.push(code.function_assignment(function));
                }
                Statement::ClassDecl(class) => {
                    code.declare(&class.name);
                    rest.push(code.class_assignment(class));
                }
                Statement::LetDecl(decl) => {
                    rest.push(code.declarations(decl.declarations, decl.span, true));
                }
                Statement::ConstDecl(decl) => {
                    rest.push(code.declarations(decl.declarations, decl.span, true));
                }
                other => rest.push(code.statement(other)),
            }
        }
        hoisted.append(&mut rest);
        *body = hoisted;
        code
    }

    fn id(&mut self) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id += 1;
        id
    }

    fn declare(&mut self, name: &str) {
        if !self.names.iter().any(|n| n == name) {
            self.names.push(name.to_string());
        }
    }

    fn identifier(&mut self, name: &str, span: Span) -> Expression {
        Expression::Identifier(IdentifierExpr {
            id: self.id(),
            span,
            name: name.to_string(),
        })
    }

    fn assign(&mut self, name: &str, value: Expression, span: Span) -> Expression {
        let left = self.identifier(name, span);
        Expression::Assign(AssignExpr {
            id: self.id(),
            span,
            left: Box::new(left),
            right: Box::new(value),
        })
    }

    fn expression_statement(&mut self, expression: Expression, span: Span) -> Statement {
        Statement::Expression(ExpressionStmt {
            id: self.id(),
            span,
            expression: Box::new(expression),
        })
    }

    fn function_assignment(&mut self, function: FunctionDeclStmt) -> Statement {
        let span = function.span;
        let name = function.name.clone();
        let value = Expression::FunctionExpr(FunctionExprData {
            id: function.id,
            source: function.source,
            span,
            name: Some(function.name),
            params: function.params,
            body: function.body,
            is_generator: function.is_generator,
            is_async: function.is_async,
            inferred_name: true,
            is_arrow: false,
            is_method: false,
            contains_arrow: function.contains_arrow,
        });
        let assignment = self.assign(&name, value, span);
        self.expression_statement(assignment, span)
    }

    /// `class A {}` as `A = class A {}`.
    fn class_assignment(&mut self, class: ClassDeclStmt) -> Statement {
        let ClassDeclStmt { id, span, name, superclass, body } = class;
        let value = Expression::ClassExpr(ClassExprData { id, span, name: Some(name.clone()), superclass, body });
        let assignment = self.assign(&name, value, span);
        self.expression_statement(assignment, span)
    }

    /// The pattern with every name it binds declared, and assigned to instead.
    fn assigning(&mut self, binding: Binding, span: Span) -> Binding {
        match binding {
            Binding::Ident(name) => {
                self.declare(&name);
                Binding::Target(Box::new(self.identifier(&name, span)))
            }
            Binding::ObjectPattern(props) => Binding::ObjectPattern(
                props
                    .into_iter()
                    .map(|mut prop| {
                        prop.target = match prop.target {
                            ObjectPatternTarget::Ident(name) => {
                                self.declare(&name);
                                ObjectPatternTarget::Expr(self.identifier(&name, span))
                            }
                            ObjectPatternTarget::Pattern(nested) => ObjectPatternTarget::Pattern(Box::new(self.assigning(*nested, span))),
                            other => other,
                        };
                        prop.shorthand = false;
                        prop
                    })
                    .collect(),
            ),
            Binding::ArrayPattern(elements) => Binding::ArrayPattern(
                elements
                    .into_iter()
                    .map(|mut element| {
                        element.binding = element.binding.map(|binding| self.assigning(binding, span));
                        element
                    })
                    .collect(),
            ),
            target => target,
        }
    }

    /// `var a = 1, b` as the expression `a = 1`, declaring both. `None`
    /// when nothing is assigned. Destructuring keeps the declaration.
    fn declarators_expression(
        &mut self,
        declarations: &[VarDeclarator],
    ) -> Option<Option<Expression>> {
        if declarations
            .iter()
            .any(|d| !matches!(d.binding, Binding::Ident(_)))
        {
            return None;
        }
        let mut combined: Option<Expression> = None;
        for declarator in declarations {
            let Binding::Ident(name) = &declarator.binding else {
                continue;
            };
            self.declare(name);
            let Some(init) = &declarator.init else {
                continue;
            };
            let assignment = self.assign(name, (**init).clone(), declarator.span);
            combined = Some(match combined {
                None => assignment,
                Some(left) => {
                    let span = left.span().merge(assignment.span());
                    Expression::Binary(BinaryExpr {
                        id: self.id(),
                        span,
                        op: BinaryOp::Comma,
                        left: Box::new(left),
                        right: Box::new(assignment),
                    })
                }
            });
        }
        Some(combined)
    }

    /// A declaration statement as assignments; `lexical` is for top-level
    /// `let` and `const`, which are kept as declarations if they cannot be
    /// converted.
    fn declarations(
        &mut self,
        declarations: Vec<VarDeclarator>,
        span: Span,
        lexical: bool,
    ) -> Statement {
        if declarations.iter().any(|decl| !matches!(decl.binding, Binding::Ident(_))) {
            return self.pattern_declarations(declarations, span);
        }
        match self.declarators_expression(&declarations) {
            Some(Some(expression)) => self.expression_statement(expression, span),
            Some(None) => Statement::Empty(EmptyStmt {
                id: self.id(),
                span,
            }),
            None if lexical => Statement::LetDecl(crate::frontend::ast::LetDeclStmt {
                id: self.id(),
                span,
                declarations,
            }),
            None => Statement::VarDecl(crate::frontend::ast::VarDeclStmt {
                id: self.id(),
                span,
                declarations,
            }),
        }
    }

    /// Declarations with patterns among them, one statement each.
    fn pattern_declarations(&mut self, declarations: Vec<VarDeclarator>, span: Span) -> Statement {
        let body = declarations
            .into_iter()
            .map(|mut decl| {
                if matches!(decl.binding, Binding::Ident(_)) {
                    return self.declarations(vec![decl], span, false);
                }
                decl.binding = self.assigning(decl.binding, span);
                Statement::VarDecl(VarDeclStmt { id: self.id(), span, declarations: vec![decl] })
            })
            .collect();
        Statement::Block(BlockStmt { id: self.id(), span, body })
    }

    /// Converts `var` wherever it appears in `statement`, short of nested
    /// functions.
    fn statement(&mut self, statement: Statement) -> Statement {
        match statement {
            Statement::VarDecl(decl) => self.declarations(decl.declarations, decl.span, false),
            Statement::Block(mut block) => {
                block.body = self.statements(block.body);
                Statement::Block(block)
            }
            Statement::Labeled(mut labeled) => {
                labeled.body = Box::new(self.statement(*labeled.body));
                Statement::Labeled(labeled)
            }
            Statement::If(mut if_stmt) => {
                if_stmt.then_branch = Box::new(self.statement(*if_stmt.then_branch));
                if_stmt.else_branch = if_stmt
                    .else_branch
                    .map(|branch| Box::new(self.statement(*branch)));
                Statement::If(if_stmt)
            }
            Statement::With(mut with) => {
                with.body = Box::new(self.statement(*with.body));
                Statement::With(with)
            }
            Statement::While(mut while_stmt) => {
                while_stmt.body = Box::new(self.statement(*while_stmt.body));
                Statement::While(while_stmt)
            }
            Statement::DoWhile(mut do_while) => {
                do_while.body = Box::new(self.statement(*do_while.body));
                Statement::DoWhile(do_while)
            }
            Statement::For(mut for_stmt) => {
                for_stmt.init = for_stmt.init.map(|init| Box::new(self.statement(*init)));
                for_stmt.body = Box::new(self.statement(*for_stmt.body));
                Statement::For(for_stmt)
            }
            Statement::ForIn(mut for_in) => {
                for_in.left = self.loop_target(for_in.left);
                for_in.body = Box::new(self.statement(*for_in.body));
                Statement::ForIn(for_in)
            }
            Statement::ForOf(mut for_of) => {
                for_of.left = self.loop_target(for_of.left);
                for_of.body = Box::new(self.statement(*for_of.body));
                Statement::ForOf(for_of)
            }
            Statement::Try(mut try_stmt) => {
                try_stmt.body = Box::new(self.statement(*try_stmt.body));
                try_stmt.catch_body = try_stmt
                    .catch_body
                    .map(|body| Box::new(self.statement(*body)));
                try_stmt.finally_body = try_stmt
                    .finally_body
                    .map(|body| Box::new(self.statement(*body)));
                Statement::Try(try_stmt)
            }
            Statement::Switch(mut switch) => {
                for case in &mut switch.cases {
                    let body = std::mem::take(&mut case.body);
                    case.body = self.statements(body);
                }
                Statement::Switch(switch)
            }
            other => other,
        }
    }

    fn statements(&mut self, statements: Vec<Statement>) -> Vec<Statement> {
        statements
            .into_iter()
            .map(|statement| self.statement(statement))
            .collect()
    }

    fn loop_target(&mut self, left: ForInOfLeft) -> ForInOfLeft {
        match left {
            ForInOfLeft::VarDecl(name) => {
                self.declare(&name);
                ForInOfLeft::Identifier(name)
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::Parser;

    fn rewrite(source: &str) -> (Vec<Statement>, Vec<String>) {
        let mut script = Parser::new(source).parse().expect("parses");
        let code = GlobalCode::rewrite(&mut script.body);
        (script.body, code.names)
    }

    #[test]
    fn declarations_become_hoisted_names() {
        let (body, names) = rewrite(
            "var a = 1, b; f(); function f() {} for (var i = 0; i < 1; i++) {} for (var k in o) {}",
        );
        assert_eq!(names, ["a", "b", "f", "i", "k"]);
        assert!(
            matches!(body[0], Statement::Expression(_)),
            "f is assigned first"
        );
        assert!(
            body.iter()
                .all(|s| !matches!(s, Statement::VarDecl(_) | Statement::FunctionDecl(_)))
        );
    }

    #[test]
    fn nested_functions_keep_their_own_declarations() {
        let (body, names) = rewrite("var a = function () { var inner = 1; };");
        assert_eq!(names, ["a"]);
        let Statement::Expression(statement) = &body[0] else {
            panic!("expected an assignment");
        };
        let Expression::Assign(assign) = statement.expression.as_ref() else {
            panic!("expected an assignment");
        };
        let Expression::FunctionExpr(function) = assign.right.as_ref() else {
            panic!("expected a function");
        };
        let Statement::Block(block) = function.body.as_ref() else {
            panic!("expected a body");
        };
        assert!(matches!(block.body[0], Statement::VarDecl(_)));
    }

    #[test]
    fn destructuring_assigns_to_the_names_it_declares() {
        let (body, names) = rewrite("var { a, b: [c] } = o;");
        assert_eq!(names, ["a", "c"]);
        assert!(matches!(body[0], Statement::Block(_)));
    }
}
