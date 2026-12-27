//! Object literals nothing else sees: `const p = { x: 1, y: 2 }` whose every use is `p.x`,
//! `p.x = v`, `p.x += v` or `p.x++` is lowered to one local slot per property, with no object.

use crate::frontend::ast::*;

/// The statements of `body` that declare a replaceable object, by index.
pub(super) fn replaceable(body: &[Statement]) -> Vec<usize> {
    let mut found = Vec::new();
    for (index, statement) in body.iter().enumerate() {
        let Some((name, literal)) = declaration(statement) else { continue };
        let Some(keys) = literal_keys(literal) else { continue };
        let init = literal.properties.iter().filter_map(|property| match property {
            ObjectPropertyOrSpread::Property(property) => Some(&property.value),
            ObjectPropertyOrSpread::Spread(_) => None,
        });
        let mut before = Uses::new(name, &keys);
        before.statements(&body[..index]);
        init.for_each(|value| before.expression(value));
        let mut after = Uses::new(name, &keys);
        after.statements(&body[index + 1..]);
        if !before.bail && before.allowed + before.other == 0 && !after.bail && after.other == 0 {
            found.push(index);
        }
    }
    found
}

/// `let name = { ... }` or `const name = { ... }` as a statement of its own.
pub(super) fn declaration(statement: &Statement) -> Option<(&str, &ObjectLiteralExpr)> {
    let declarations = match statement {
        Statement::LetDecl(LetDeclStmt { declarations, .. }) | Statement::ConstDecl(ConstDeclStmt { declarations, .. }) => declarations,
        _ => return None,
    };
    let [VarDeclarator { binding: Binding::Ident(name), init: Some(init), .. }] = declarations.as_slice() else { return None };
    match init.as_ref() {
        Expression::ObjectLiteral(literal) => Some((name, literal)),
        _ => None,
    }
}

/// The keys of a literal of plain data properties, none of them a function that would take its
/// name from the key.
fn literal_keys(literal: &ObjectLiteralExpr) -> Option<Vec<&str>> {
    let mut keys: Vec<&str> = Vec::new();
    for property in &literal.properties {
        let ObjectPropertyOrSpread::Property(property) = property else { return None };
        let ObjectPropertyKey::Static(key) = &property.key else { return None };
        if property.kind != ObjectPropertyKind::Data || key == "__proto__" || keys.contains(&key.as_str()) {
            return None;
        }
        if matches!(property.value, Expression::FunctionExpr(_) | Expression::ArrowFunction(_) | Expression::ClassExpr(_)) {
            return None;
        }
        keys.push(key);
    }
    (!keys.is_empty()).then_some(keys)
}

/// `name.key` with nothing optional about it.
pub(super) fn plain_member(member: &MemberExpr) -> Option<(&IdentifierExpr, &str)> {
    match (member.object.as_ref(), &member.property) {
        (Expression::Identifier(object), MemberProperty::Identifier(key)) if !member.optional => Some((object, key)),
        _ => None,
    }
}

/// Counts the uses of one name in the statements it is declared for: `allowed` ones are the
/// reads and writes of its keys, `other` ones are everything else. Where a name is shadowed
/// its uses count too, which only keeps an object that might have been replaced.
struct Uses<'a> {
    name: &'a str,
    keys: &'a [&'a str],
    allowed: u32,
    other: u32,
    nested: u32,
    /// Inside what is assigned to or called, where a read of a key is not lowered as one.
    target: u32,
    bail: bool,
}

impl<'a> Uses<'a> {
    fn new(name: &'a str, keys: &'a [&'a str]) -> Self {
        Uses { name, keys, allowed: 0, other: 0, nested: 0, target: 0, bail: false }
    }

    fn is_key_of_name(&self, member: &MemberExpr) -> bool {
        self.nested == 0
            && self.target == 0
            && plain_member(member).is_some_and(|(object, key)| object.name == self.name && self.keys.contains(&key))
    }

    fn statements(&mut self, statements: &[Statement]) {
        statements.iter().for_each(|statement| self.statement(statement));
    }

    fn target(&mut self, expression: &Expression) {
        self.target += 1;
        self.expression(expression);
        self.target -= 1;
    }

    fn written(&mut self, expression: &Expression) {
        match expression {
            Expression::Member(member) if self.is_key_of_name(member) => self.allowed += 1,
            other => self.target(other),
        }
    }

    fn function(&mut self, params: &[Param], body: &Statement) {
        self.nested += 1;
        params.iter().for_each(|param| self.param(param));
        self.statement(body);
        self.nested -= 1;
    }

    fn param(&mut self, param: &Param) {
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

    fn mentions(&mut self, name: &str) {
        if name == self.name {
            self.other += 1;
        }
    }

    fn binding(&mut self, binding: &Binding, assigns: bool) {
        match binding {
            Binding::Ident(name) => {
                if assigns {
                    self.mentions(name);
                }
            }
            Binding::ObjectPattern(props) => self.object_pattern(props, assigns),
            Binding::ArrayPattern(elements) => self.array_pattern(elements, assigns),
            Binding::Target(target) => self.target(target),
        }
    }

    fn object_pattern(&mut self, props: &[ObjectPatternProp], assigns: bool) {
        for prop in props {
            if let Some(key) = &prop.computed {
                self.expression(key);
            }
            match &prop.target {
                ObjectPatternTarget::Ident(name) => {
                    if assigns {
                        self.mentions(name);
                    }
                }
                ObjectPatternTarget::Expr(target) => self.target(target),
                ObjectPatternTarget::Pattern(inner) => self.binding(inner, assigns),
            }
            if let Some(value) = &prop.default_init {
                self.expression(value);
            }
        }
    }

    fn array_pattern(&mut self, elements: &[ArrayPatternElem], assigns: bool) {
        for element in elements {
            if let Some(binding) = &element.binding {
                self.binding(binding, assigns);
            }
            if let Some(value) = &element.default_init {
                self.expression(value);
            }
        }
    }

    fn declarations(&mut self, declarations: &[VarDeclarator]) {
        for declaration in declarations {
            self.binding(&declaration.binding, false);
            declaration.init.iter().for_each(|value| self.expression(value));
        }
    }

    fn statement(&mut self, statement: &Statement) {
        if crate::runtime::stack::is_low() {
            self.bail = true;
        }
        if self.bail {
            return;
        }
        match statement {
            Statement::Block(block) => self.statements(&block.body),
            Statement::Labeled(s) => self.statement(&s.body),
            Statement::If(s) => {
                self.expression(&s.condition);
                self.statement(&s.then_branch);
                s.else_branch.iter().for_each(|branch| self.statement(branch));
            }
            Statement::With(_) => self.bail = true,
            Statement::While(s) => {
                self.expression(&s.condition);
                self.statement(&s.body);
            }
            Statement::DoWhile(s) => {
                self.statement(&s.body);
                self.expression(&s.condition);
            }
            Statement::For(s) => {
                s.init.iter().for_each(|init| self.statement(init));
                s.condition.iter().chain(&s.update).for_each(|part| self.expression(part));
                self.statement(&s.body);
            }
            Statement::ForIn(ForInStmt { left, right, body, .. }) | Statement::ForOf(ForOfStmt { left, right, body, .. }) => {
                match left {
                    ForInOfLeft::VarDecl(_) | ForInOfLeft::LetDecl(_) | ForInOfLeft::ConstDecl(_) => {}
                    ForInOfLeft::Identifier(name) => self.mentions(name),
                    ForInOfLeft::VarBinding(binding) | ForInOfLeft::LetBinding(binding) | ForInOfLeft::ConstBinding(binding) => {
                        self.binding(binding, false)
                    }
                    ForInOfLeft::Pattern(binding) => self.binding(binding, true),
                }
                self.expression(right);
                self.statement(body);
            }
            Statement::Return(s) => s.argument.iter().for_each(|value| self.expression(value)),
            Statement::Break(_) | Statement::Continue(_) | Statement::Empty(_) => {}
            Statement::Expression(s) => self.expression(&s.expression),
            Statement::VarDecl(VarDeclStmt { declarations, .. })
            | Statement::LetDecl(LetDeclStmt { declarations, .. })
            | Statement::ConstDecl(ConstDeclStmt { declarations, .. }) => self.declarations(declarations),
            Statement::FunctionDecl(f) => {
                self.mentions(&f.name);
                self.function(&f.params, &f.body);
            }
            Statement::ClassDecl(class) => {
                self.mentions(&class.name);
                self.class(class.superclass.as_deref(), &class.body);
            }
            Statement::Throw(s) => self.expression(&s.argument),
            Statement::Try(s) => {
                self.statement(&s.body);
                s.catch_body.iter().chain(&s.finally_body).for_each(|body| self.statement(body));
            }
            Statement::Switch(s) => {
                self.expression(&s.discriminant);
                for case in &s.cases {
                    case.test.iter().for_each(|test| self.expression(test));
                    self.statements(&case.body);
                }
            }
            Statement::Later(later) => {
                if later.free.iter().any(|free| &**free == self.name) {
                    self.other += 1;
                }
            }
        }
    }

    fn class(&mut self, superclass: Option<&Expression>, body: &ClassBody) {
        self.nested += 1;
        superclass.into_iter().for_each(|parent| self.expression(parent));
        for member in &body.members {
            if let ClassMemberKey::Computed(key) = &member.key {
                self.expression(key);
            }
            match &member.kind {
                ClassMemberKind::Method(f) | ClassMemberKind::Get(f) | ClassMemberKind::Set(f) => self.function(&f.params, &f.body),
                ClassMemberKind::Field(value) => value.iter().for_each(|value| self.expression(value)),
            }
        }
        self.nested -= 1;
    }

    fn arguments(&mut self, arguments: &[CallArg]) {
        for argument in arguments {
            match argument {
                CallArg::Expr(value) | CallArg::Spread(value) => self.expression(value),
            }
        }
    }

    fn expression(&mut self, expression: &Expression) {
        if crate::runtime::stack::is_low() {
            self.bail = true;
        }
        if self.bail {
            return;
        }
        match expression {
            Expression::Literal(_) | Expression::Target(_) | Expression::This(_) | Expression::NewTarget(_) | Expression::Super(_) => {}
            Expression::Identifier(e) => {
                if e.name == "eval" {
                    self.bail = true;
                }
                self.mentions(&e.name);
            }
            Expression::Binary(e) => {
                self.expression(&e.left);
                self.expression(&e.right);
            }
            Expression::Unary(e) if e.op == UnaryOp::Delete => self.target(&e.argument),
            Expression::Unary(e) => self.expression(&e.argument),
            Expression::Call(e) => {
                self.target(&e.callee);
                self.arguments(&e.args);
            }
            Expression::New(e) => {
                self.target(&e.callee);
                self.arguments(&e.args);
            }
            Expression::Assign(e) => {
                self.written(&e.left);
                self.expression(&e.right);
            }
            Expression::LogicalAssign(e) => {
                self.target(&e.left);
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
                if self.is_key_of_name(e) {
                    self.allowed += 1;
                } else {
                    self.expression(&e.object);
                    if let MemberProperty::Expression(key) = &e.property {
                        self.expression(key);
                    }
                }
            }
            Expression::FunctionExpr(f) => self.function(&f.params, &f.body),
            Expression::ArrowFunction(f) => match &f.body {
                ArrowBody::Expression(body) => {
                    self.nested += 1;
                    f.params.iter().for_each(|param| self.param(param));
                    self.expression(body);
                    self.nested -= 1;
                }
                ArrowBody::Block(body) => self.function(&f.params, body),
            },
            Expression::PrefixIncrement(e) | Expression::PrefixDecrement(e) | Expression::PostfixIncrement(e) | Expression::PostfixDecrement(e) => {
                self.written(&e.argument)
            }
            Expression::ClassExpr(e) => self.class(e.superclass.as_deref(), &e.body),
            Expression::Yield(e) => e.argument.iter().for_each(|value| self.expression(value)),
            Expression::Await(e) => self.expression(&e.argument),
        }
    }
}

#[cfg(test)]
mod tests {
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

    fn run(body: &str) -> (String, usize) {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm.run_script(&host, "0;").expect("runs");
        let base = realm.collect(&mut |_| Vec::new()).total_objects;
        let source = format!("function f() {{ {body} }} console.log(String(f()));");
        realm.run_script(&host, &source).expect("runs");
        let made = realm.collect(&mut |_| Vec::new()).total_objects.saturating_sub(base);
        let printed = lines.borrow().join("|");
        (printed, made)
    }

    fn stressed() -> bool {
        std::env::var_os("LIORA_GC_STRESS").is_some()
    }

    fn replaced(body: &str, expected: &str) {
        let (printed, made) = run(&format!("let s = 0; for (let i = 0; i < 500; i++) {{ {body} }} return s;"));
        assert_eq!(printed, expected);
        assert!(made < 100 || stressed(), "{made} objects made for {body}");
    }

    fn kept(body: &str, expected: &str) {
        let (printed, made) = run(&format!("let s = 0; for (let i = 0; i < 500; i++) {{ {body} }} return s;"));
        assert_eq!(printed, expected);
        assert!(made >= 100 || stressed(), "only {made} objects made for {body}");
    }

    #[test]
    fn reads_and_writes_of_the_keys_make_no_object() {
        replaced("const p = { x: i, y: 1 }; s += p.x + p.y;", "125250");
        replaced("let p = { x: i, y: 1 }; p.x += 2; p.y = p.x * 2; p.x++; --p.y; s += p.x + p.y;", "377250");
        replaced("const p = { x: 1 }; s += (p.x = 4) + (p.x += 1) + p.x++ + p.x;", "10000");
    }

    #[test]
    fn the_initializers_run_in_order_and_again_in_each_iteration() {
        let (printed, made) = run("const log = []; for (let i = 0; i < 3; i++) { const p = { a: log.push('a' + i), b: log.push('b' + i), c: undefined }; if (p.c === undefined) p.c = i; log.push(p.a + p.b + p.c); } return log.join();");
        assert_eq!(printed, "a0,b0,3,a1,b1,10,a2,b2,17");
        assert!(made < 100 || stressed());
    }

    #[test]
    fn a_use_of_the_whole_object_keeps_it() {
        kept("const p = { x: i }; s += Object.keys(p).length;", "500");
        kept("const p = { x: i }; const q = p; s += q.x > -1;", "500");
        kept("const p = { x: i }; s += JSON.stringify(p).length > 0;", "500");
        kept("const p = { x: i }; const { x } = p; s += x > -1;", "500");
        kept("const p = { x: i }; s += typeof p === 'object';", "500");
        kept("const p = { x: i }; s += Object.keys({ ...p }).length;", "500");
        kept("const p = { x: i }; s += delete p.x;", "500");
        kept("let p = { x: i }; p = { x: 2 }; s += p.x;", "1000");
    }

    #[test]
    fn a_call_through_the_object_keeps_it_for_this() {
        kept("const p = { x: i }; s += [].concat(p).length;", "500");
        let (printed, _) = run("const p = { x: 1, f: function () { return this.x; } }; return p.f();");
        assert_eq!(printed, "1");
    }

    #[test]
    fn a_key_the_literal_lacks_keeps_it() {
        kept("const p = { x: i }; s += p.y === undefined; p.z = 1; s += p.z;", "1000");
        kept("const p = { x: i }; s += 'x' in p;", "500");
    }

    #[test]
    fn closures_see_the_object() {
        kept("const p = { x: i }; const g = () => p.x; p.x = 2; s += g();", "1000");
        kept("const p = { x: i }; function g() { return p.x; } s += g() > -1;", "500");
        kept("const p = { x: i }; s += (class { static v = p.x }).v > -1;", "500");
    }

    #[test]
    fn what_is_not_a_plain_literal_stays_an_object() {
        kept("const p = { x: i, get y() { return 1; } }; s += p.x + p.y > 0;", "500");
        kept("const p = { x: i, m() { return 1; } }; s += p.x > -1;", "500");
        kept("const k = 'x'; const p = { [k]: i }; s += p.x > -1;", "500");
        kept("const q = { y: 1 }; const p = { ...q, x: i }; s += p.x > -1;", "500");
        kept("const p = { __proto__: null, x: i }; s += p.x > -1;", "500");
        kept("const p = { x: i, x: 2 }; s += p.x;", "1000");
        kept("const p = { f: () => 1 }; s += p.f.name === 'f';", "500");
        kept("const p = { f: function () {} }; s += p.f.name === 'f';", "500");
    }

    #[test]
    fn a_use_before_the_declaration_still_throws() {
        let (printed, _) = run("try { p.x; } catch (e) { return e.name; } const p = { x: 1 }; return 'no';");
        assert_eq!(printed, "TypeError");
        let (printed, _) = run("try { const p = { x: p.x }; return 'no'; } catch (e) { return 'threw'; }");
        assert_eq!(printed, "threw");
    }

    #[test]
    fn a_shadowing_name_resolves_to_its_own_binding() {
        replaced("const p = { x: 1 }; { const p = { x: 5 }; s += p.x; } s += p.x;", "3000");
        kept("const p = { x: 1 }; { const p = { y: 5 }; s += p.y; } s += p.x;", "3000");
        kept("const p = { x: 1 }; s += ((p) => p.x)({ x: 7 }) + p.x;", "4000");
    }

    #[test]
    fn direct_eval_and_with_see_the_name() {
        kept("const p = { x: i }; s += eval('p.x') > -1;", "500");
        kept("const o = {}; const p = { x: i }; with (o) { s += p.x > -1; }", "500");
    }

    #[test]
    fn generators_and_async_functions_keep_the_slots() {
        let (printed, _) = run("function* g() { const p = { x: 1 }; while (p.x < 4) { yield p.x; p.x++; } return p.x; } const it = g(); const out = []; for (let r = it.next(); !r.done; r = it.next()) out.push(r.value); return out.concat(it.next().done).join();");
        assert_eq!(printed, "1,2,3,true");
    }
}
