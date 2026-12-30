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
use crate::runtime::heap::global_lex::ScriptDeclarations;
use crate::frontend::ast::{
    AssignExpr, BinaryExpr, BinaryOp, Binding, BlockStmt, ClassDeclStmt, ClassExprData, EmptyStmt, Expression, ExpressionStmt, ForInOfLeft,
    FunctionDeclStmt, FunctionExprData, IdentifierExpr, NodeId, ObjectPatternTarget, Statement, VarDeclStmt, VarDeclarator,
};

/// Node ids for synthetic nodes, clear of the parser's (sequential) and the
/// lowering's synthetic constructor ids (bit 30).
const SYNTHETIC: u32 = 1 << 31;

/// Marks the identifier a top-level `let`, `const` or `class` initializes.
const INITIALIZES: u32 = 1 << 29;

/// Whether the identifier with this id is the target of a global lexical declaration's initializer.
pub fn initializes_lexical(id: NodeId) -> bool {
    id.0 & (SYNTHETIC | INITIALIZES) == SYNTHETIC | INITIALIZES
}

pub struct GlobalCode {
    /// What the script declares at the top level, in source order.
    pub declared: ScriptDeclarations,
    next_id: u32,
    annex_b: Vec<NodeId>,
}

impl GlobalCode {
    /// Rewrites `body`, the statements of one script, in place. `lexical` is for a script, whose
    /// top-level `let`, `const` and `class` belong to the realm; in eval code they stay local.
    pub fn rewrite(body: &mut Vec<Statement>, lexical: bool) -> Self {
        let mut code = Self {
            declared: ScriptDeclarations::default(),
            next_id: SYNTHETIC,
            annex_b: Vec::new(),
        };
        if !body.iter().take_while(|statement| matches!(statement, Statement::Expression(_))).any(crate::realm::is_use_strict_directive) {
            for (name, id) in crate::ir::annex_b::in_statements(body) {
                if !code.declared.annex_b.contains(&name) {
                    code.declared.annex_b.push(name);
                }
                code.annex_b.push(id);
            }
        }
        let mut hoisted = Vec::new();
        let mut kept = 0;
        for at in 0..body.len() {
            let span = body[at].span();
            let statement = std::mem::replace(&mut body[at], Statement::Empty(EmptyStmt { id: NodeId(0), span }));
            let rewritten = match without_labels(statement) {
                Statement::FunctionDecl(function) => {
                    code.declare_function(&function.name);
                    hoisted.push(code.function_assignment(function));
                    continue;
                }
                Statement::ClassDecl(class) if lexical => {
                    code.declare_lexical(&class.name, false);
                    code.class_assignment(class)
                }
                Statement::LetDecl(decl) if lexical => code.declarations(decl.declarations, decl.span, Some(false)),
                Statement::ConstDecl(decl) if lexical => code.declarations(decl.declarations, decl.span, Some(true)),
                other => code.statement(other),
            };
            body[kept] = rewritten;
            kept += 1;
        }
        body.truncate(kept);
        if !hoisted.is_empty() {
            hoisted.append(body);
            *body = hoisted;
        }
        code
    }

    fn id(&mut self) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id += 1;
        id
    }

    fn declare(&mut self, name: &str) {
        if !self.declared.vars.iter().any(|n| n == name) {
            self.declared.vars.push(name.to_string());
        }
    }

    fn declare_function(&mut self, name: &str) {
        if !self.declared.functions.iter().any(|n| n == name) {
            self.declared.functions.push(name.to_string());
        }
    }

    fn declare_lexical(&mut self, name: &str, constant: bool) {
        self.declared.lexical.push((name.to_string(), constant));
    }

    fn initialized_identifier(&mut self, name: &str, span: Span) -> Expression {
        let id = NodeId(self.id().0 | INITIALIZES);
        Expression::Identifier(IdentifierExpr { id, span, name: name.to_string() })
    }

    fn identifier(&mut self, name: &str, span: Span) -> Expression {
        Expression::Identifier(IdentifierExpr {
            id: self.id(),
            span,
            name: name.to_string(),
        })
    }

    fn assign(&mut self, name: &str, value: Expression, span: Span, lexical: bool) -> Expression {
        let left = if lexical { self.initialized_identifier(name, span) } else { self.identifier(name, span) };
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
            class_ctor: false,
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
            has_eval: function.has_eval,
        });
        let assignment = self.assign(&name, value, span, false);
        self.expression_statement(assignment, span)
    }

    /// `class A {}` as `A = class A {}`.
    fn class_assignment(&mut self, class: ClassDeclStmt) -> Statement {
        let ClassDeclStmt { id, span, name, superclass, body } = class;
        let value = Expression::ClassExpr(ClassExprData { id, span, name: Some(name.clone()), inferred_name: false, superclass, body });
        let assignment = self.assign(&name, value, span, true);
        self.expression_statement(assignment, span)
    }

    /// The pattern with every name it binds declared, and assigned to instead; `lexical` is
    /// `Some(constant)` for a `let` or `const`.
    fn assigning(&mut self, binding: Binding, span: Span, lexical: Option<bool>) -> Binding {
        match binding {
            Binding::Ident(name) => {
                Binding::Target(Box::new(self.declared_target(&name, span, lexical)))
            }
            Binding::ObjectPattern(props) => Binding::ObjectPattern(
                props
                    .into_iter()
                    .map(|mut prop| {
                        prop.target = match prop.target {
                            ObjectPatternTarget::Ident(name) => {
                                ObjectPatternTarget::Expr(self.declared_target(&name, span, lexical))
                            }
                            ObjectPatternTarget::Pattern(nested) => ObjectPatternTarget::Pattern(Box::new(self.assigning(*nested, span, lexical))),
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
                        element.binding = element.binding.map(|binding| self.assigning(binding, span, lexical));
                        element
                    })
                    .collect(),
            ),
            target => target,
        }
    }

    /// The name declared, as a target to assign or initialize.
    fn declared_target(&mut self, name: &str, span: Span, lexical: Option<bool>) -> Expression {
        match lexical {
            Some(constant) => {
                self.declare_lexical(name, constant);
                self.initialized_identifier(name, span)
            }
            None => {
                self.declare(name);
                self.identifier(name, span)
            }
        }
    }

    /// `var a = 1, b` as the expression `a = 1`, declaring both. `None`
    /// when nothing is assigned. Destructuring keeps the declaration.
    fn declarators_expression(
        &mut self,
        declarations: &[VarDeclarator],
        lexical: Option<bool>,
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
            match lexical {
                Some(constant) => self.declare_lexical(name, constant),
                None => self.declare(name),
            }
            let init = match &declarator.init {
                Some(init) => (**init).clone(),
                None if lexical.is_some() => self.identifier("undefined", declarator.span),
                None => continue,
            };
            let assignment = self.assign(name, init, declarator.span, lexical.is_some());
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

    /// A declaration statement as assignments; `lexical` is `Some(constant)` for a top-level `let`
    /// or `const`, whose names are initialized rather than assigned.
    fn declarations(
        &mut self,
        declarations: Vec<VarDeclarator>,
        span: Span,
        lexical: Option<bool>,
    ) -> Statement {
        if declarations.iter().any(|decl| !matches!(decl.binding, Binding::Ident(_))) {
            return self.pattern_declarations(declarations, span, lexical);
        }
        match self.declarators_expression(&declarations, lexical) {
            Some(Some(expression)) => self.expression_statement(expression, span),
            _ => Statement::Empty(EmptyStmt {
                id: self.id(),
                span,
            }),
        }
    }

    /// Declarations with patterns among them, one statement each.
    fn pattern_declarations(&mut self, declarations: Vec<VarDeclarator>, span: Span, lexical: Option<bool>) -> Statement {
        let body = declarations
            .into_iter()
            .map(|mut decl| {
                if matches!(decl.binding, Binding::Ident(_)) {
                    return self.declarations(vec![decl], span, lexical);
                }
                decl.binding = self.assigning(decl.binding, span, lexical);
                Statement::VarDecl(VarDeclStmt { id: self.id(), span, declarations: vec![decl] })
            })
            .collect();
        Statement::Block(BlockStmt { id: self.id(), span, body })
    }

    /// Converts `var` wherever it appears in `statement`, short of nested
    /// functions.
    fn statement(&mut self, statement: Statement) -> Statement {
        match statement {
            Statement::VarDecl(decl) => self.declarations(decl.declarations, decl.span, None),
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
            Statement::FunctionDecl(mut function) if self.annex_b.contains(&function.id) => {
                function.annex_b = true;
                Statement::FunctionDecl(function)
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

    fn statements(&mut self, mut statements: Vec<Statement>) -> Vec<Statement> {
        for slot in &mut statements {
            let span = slot.span();
            let taken = std::mem::replace(slot, Statement::Empty(EmptyStmt { id: NodeId(0), span }));
            *slot = self.statement(without_labels(taken));
        }
        statements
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

/// A labelled function declaration in a statement list is the declaration itself.
fn without_labels(statement: Statement) -> Statement {
    match statement {
        Statement::Labeled(labeled) if matches!(labeled.body.as_ref(), Statement::FunctionDecl(_)) => *labeled.body,
        Statement::Labeled(mut labeled) if matches!(labeled.body.as_ref(), Statement::Labeled(_)) => {
            labeled.body = Box::new(without_labels(*labeled.body));
            if matches!(labeled.body.as_ref(), Statement::FunctionDecl(_)) { *labeled.body } else { Statement::Labeled(labeled) }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::Parser;

    fn rewrite(source: &str) -> (Vec<Statement>, Vec<String>) {
        let mut script = Parser::new(source).parse().expect("parses");
        let code = GlobalCode::rewrite(&mut script.body, true);
        let mut names = code.declared.vars.clone();
        names.extend(code.declared.functions.clone());
        names.sort();
        (script.body, names)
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
#[cfg(test)]
mod scope_tests {
    use crate::host::HostHooks;
    use crate::realm::Realm;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Capture(Rc<RefCell<Vec<String>>>);

    impl HostHooks for Capture {
        fn print(&self, args: &[&str]) {
            self.0.borrow_mut().push(args.join(" "));
        }
    }

    fn printed_by(script: &str) -> Vec<String> {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let mut realm = Realm::new();
        realm.heap.init_test262_globals();
        realm.run_script(&Capture(lines.clone()), script).expect("script runs");
        lines.take()
    }

    #[test]
    fn lexical_bindings_shadow_the_global_object_and_start_uninitialized() {
        let lines = printed_by(
            "const log = [];
            try { early; } catch (e) { log.push(e.name); }
            try { typeof early; } catch (e) { log.push('typeof ' + e.name); }
            let early = 1; const fixed = 2; globalThis.early = 'object'; var plain = 3;
            try { fixed = 3; } catch (e) { log.push(e.name); }
            log.push(early, typeof globalThis.fixed, Object.getOwnPropertyDescriptor(globalThis, 'plain').configurable, delete globalThis.plain);
            function read() { return early; } early = 5; log.push(read());
            console.log(log.join(' '));",
        );
        assert_eq!(lines, ["ReferenceError typeof ReferenceError TypeError 1 undefined false false 5"]);
    }

    #[test]
    fn a_script_may_not_redeclare_what_another_declared() {
        let lines = printed_by(
            "const log = [];
            let a = 1; var v = 1; function f() {}
            for (const source of ['let a;', 'var a;', 'let v;', 'let f;', 'function a() {}', 'let undefined;']) {
                try { $262.evalScript(source); log.push('ok'); } catch (e) { log.push(e.name); }
            }
            $262.evalScript('var v; let fresh = 9;');
            log.push(fresh, typeof globalThis.fresh);
            try { $262.evalScript('let one; let fresh;'); } catch (e) { log.push(e.name); }
            console.log(log.join(' '));",
        );
        assert_eq!(lines, ["SyntaxError SyntaxError SyntaxError SyntaxError SyntaxError SyntaxError 9 undefined SyntaxError"]);
    }

    #[test]
    fn functions_in_blocks_of_global_code_also_take_a_var() {
        let lines = printed_by(
            "const log = [];
            log.push(typeof early);
            { function early() {} }
            switch (1) { case 1: function inSwitch() {} }
            log.push(typeof early, typeof inSwitch, Object.getOwnPropertyDescriptor(globalThis, 'early').configurable);
            console.log(log.join(' '));",
        );
        assert_eq!(lines, ["undefined function function false"]);
    }
}
