//! The cover grammar: object and array literals that turn out to be assignment patterns.

use super::*;
use crate::fast_hash::HashSet;
use crate::frontend::ast::{ArrayPatternElem, ObjectPatternProp, ObjectPatternTarget};

/// What the parser notes about expressions that the tree does not show.
#[derive(Default)]
pub(super) struct Marks {
    /// Literals, assignments and optional chains that were written in parentheses.
    parenthesized: HashSet<(u32, u32)>,
    /// Literals with a comma after a spread element.
    spread_commas: HashSet<u32>,
    /// Calls that are tagged templates.
    tagged: HashSet<NodeId>,
}

fn key(span: Span) -> (u32, u32) {
    (span.start.byte_offset, span.end.byte_offset)
}

fn is_literal(expr: &Expression) -> bool {
    matches!(expr, Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_))
}

impl Parser {
    pub(super) fn mark_parenthesized(&mut self, expr: &Expression) {
        let record = match expr {
            Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_) | Expression::Assign(_) | Expression::Identifier(_) => true,
            Expression::Member(_) | Expression::Call(_) => self.has_optional_link(expr),
            _ => false,
        };
        if record {
            self.marks.parenthesized.insert(key(expr.span()));
        }
    }

    pub(super) fn mark_spread_comma(&mut self, literal_start: Span) {
        self.marks.spread_commas.insert(literal_start.start.byte_offset);
    }

    pub(super) fn mark_tagged(&mut self, call: NodeId) {
        self.marks.tagged.insert(call);
    }
}

fn bad_target(expr: &Expression) -> ParseError {
    ParseError { code: ErrorCode::EarlyInvalidAssignmentTarget, message: "invalid assignment target".to_string(), span: Some(expr.span()) }
}

impl Marks {
    fn is_parenthesized(&self, expr: &Expression) -> bool {
        self.parenthesized.contains(&key(expr.span()))
    }

    /// Whether `expr` is a chain that has `?.` in it, not counting what parentheses hide.
    pub(super) fn has_optional_link(&self, expr: &Expression) -> bool {
        let mut at = expr;
        loop {
            let next = match at {
                Expression::Member(member) if member.optional => return true,
                Expression::Call(call) if call.optional => return true,
                Expression::Member(member) => &*member.object,
                Expression::Call(call) => &*call.callee,
                _ => return false,
            };
            if self.parenthesized.contains(&key(next.span())) {
                return false;
            }
            at = next;
        }
    }

    fn is_tagged_call(&self, expr: &Expression) -> bool {
        matches!(expr, Expression::Call(call) if self.tagged.contains(&call.id))
    }

    /// A simple assignment target: a name, a property, or a call that fails when run.
    pub(crate) fn check_simple_target(&self, expr: &Expression, calls_allowed: bool) -> Result<(), ParseError> {
        match expr {
            Expression::Identifier(id) if is_import_name(&id.name) => Err(bad_target(expr)),
            Expression::Call(call) if matches!(&*call.callee, Expression::Identifier(id) if is_import_name(&id.name)) => Err(bad_target(expr)),
            Expression::Identifier(_) => Ok(()),
            Expression::Member(_) if !self.has_optional_link(expr) => Ok(()),
            Expression::Call(_) if calls_allowed && !self.has_optional_link(expr) && !self.is_tagged_call(expr) => Ok(()),
            _ => Err(bad_target(expr)),
        }
    }

    /// The pattern a literal on the left of `=` stands for.
    pub(crate) fn assignment_pattern(&self, expr: &Expression) -> Result<Binding, ParseError> {
        if self.is_parenthesized(expr) {
            return Err(bad_target(expr));
        }
        match expr {
            Expression::ObjectLiteral(object) => self.object_pattern(object),
            Expression::ArrayLiteral(array) => self.array_pattern(array),
            _ => Err(bad_target(expr)),
        }
    }

    fn target(&self, expr: &Expression) -> Result<Binding, ParseError> {
        match expr {
            Expression::Identifier(identifier) if is_import_name(&identifier.name) => Err(bad_target(expr)),
            Expression::Identifier(identifier) => Ok(Binding::Ident(identifier.name.clone())),
            Expression::Member(_) if !self.has_optional_link(expr) => Ok(Binding::Target(Box::new(expr.clone()))),
            literal if is_literal(literal) => self.assignment_pattern(literal),
            _ => Err(bad_target(expr)),
        }
    }

    fn element(&self, expr: &Expression) -> Result<(Binding, Option<Box<Expression>>), ParseError> {
        if let Expression::Assign(assign) = expr
            && !self.is_parenthesized(expr)
            && !matches!(&*assign.right, Expression::Binary(binary) if binary.span == assign.span)
        {
            let binding = self.target(&assign.left)?;
            let mut default = (*assign.right).clone();
            if let Binding::Ident(name) = &binding {
                name_anonymous_function(&mut default, name);
            }
            return Ok((binding, Some(Box::new(default))));
        }
        Ok((self.target(expr)?, None))
    }

    fn array_pattern(&self, array: &ArrayLiteralExpr) -> Result<Binding, ParseError> {
        let mut elements = Vec::with_capacity(array.elements.len());
        for (at, element) in array.elements.iter().enumerate() {
            match element {
                ArrayElement::Hole => elements.push(ArrayPatternElem { binding: None, default_init: None, rest: false }),
                ArrayElement::Expr(expr) => {
                    let (binding, default_init) = self.element(expr)?;
                    elements.push(ArrayPatternElem { binding: Some(binding), default_init, rest: false });
                }
                ArrayElement::Spread(expr) => {
                    if at + 1 != array.elements.len() || self.spread_commas.contains(&array.span.start.byte_offset) {
                        return Err(bad_target(expr));
                    }
                    elements.push(ArrayPatternElem { binding: Some(self.target(expr)?), default_init: None, rest: true });
                }
            }
        }
        Ok(Binding::ArrayPattern(elements))
    }

    fn object_pattern(&self, object: &ObjectLiteralExpr) -> Result<Binding, ParseError> {
        let mut props = Vec::with_capacity(object.properties.len());
        for (at, property) in object.properties.iter().enumerate() {
            match property {
                ObjectPropertyOrSpread::Spread(expr) => {
                    if at + 1 != object.properties.len() || self.spread_commas.contains(&object.span.start.byte_offset) {
                        return Err(bad_target(expr));
                    }
                    let target = match self.target(expr)? {
                        Binding::Ident(name) => ObjectPatternTarget::Ident(name),
                        Binding::Target(target) => ObjectPatternTarget::Pattern(Box::new(Binding::Target(target))),
                        _ => return Err(bad_target(expr)),
                    };
                    props.push(ObjectPatternProp { key: String::new(), computed: None, target, shorthand: false, default_init: None, rest: true });
                }
                ObjectPropertyOrSpread::Property(property) => {
                    if property.kind != ObjectPropertyKind::Data {
                        return Err(bad_target(&property.value));
                    }
                    let (key, computed) = match &property.key {
                        ObjectPropertyKey::Static(name) => (name.clone(), None),
                        ObjectPropertyKey::Computed(expr) => (String::new(), Some(Box::new(expr.clone()))),
                    };
                    let (binding, default_init) = self.element(&property.value)?;
                    let (target, shorthand) = match binding {
                        Binding::Ident(name) => {
                            let shorthand = computed.is_none() && key == name;
                            (ObjectPatternTarget::Ident(name), shorthand)
                        }
                        pattern => (ObjectPatternTarget::Pattern(Box::new(pattern)), false),
                    };
                    props.push(ObjectPatternProp { key, computed, target, shorthand, default_init, rest: false });
                }
            }
        }
        Ok(Binding::ObjectPattern(props))
    }

}

fn is_import_name(name: &str) -> bool {
    matches!(name, "__liora_dynamic_import" | "__liora_import_defer" | "__liora_import_source" | "__liora_meta")
}

/// The pattern an assignment's left side stands for, for code that has no marks of parentheses.
pub(crate) fn assignment_binding(expr: &Expression) -> Option<Binding> {
    Marks::default().assignment_pattern(expr).ok()
}

impl Parser {
    pub(super) fn is_parenthesized(&self, expr: &Expression) -> bool {
        self.marks.is_parenthesized(expr)
    }

    pub(super) fn in_optional_chain(&self, expr: &Expression) -> bool {
        !self.marks.is_parenthesized(expr) && self.marks.has_optional_link(expr)
    }

    pub(super) fn check_simple_target(&self, expr: &Expression, calls_allowed: bool) -> Result<(), ParseError> {
        self.marks.check_simple_target(expr, calls_allowed)
    }

    pub(super) fn assignment_pattern(&self, expr: &Expression) -> Result<Binding, ParseError> {
        self.marks.assignment_pattern(expr)
    }

    fn has_optional_link(&self, expr: &Expression) -> bool {
        !self.marks.is_parenthesized(expr) && self.marks.has_optional_link(expr)
    }

    /// An assignment expression, in which `{ a = 1 }` is read as a pattern if what follows says so.
    pub(super) fn parse_assignment_cover(&mut self, min_prec: u8) -> Result<Expression, ParseError> {
        let allowed = std::mem::take(&mut self.cover_ok);
        let outer = self.cover_init.take();
        let result = self.parse_operators(min_prec);
        let inner = std::mem::replace(&mut self.cover_init, outer);
        let expr = result?;
        if let Some(span) = inner {
            match &expr {
                Expression::Assign(assign) if is_literal(&assign.left) => {}
                literal if is_literal(literal) && allowed => {
                    self.cover_init.get_or_insert(span);
                }
                _ => return Err(self.shorthand_initializer_error(span)),
            }
        }
        Ok(expr)
    }

    pub(super) fn shorthand_initializer_error(&self, span: Span) -> ParseError {
        ParseError { code: ErrorCode::ParseUnexpectedToken, message: "invalid shorthand property initializer".to_string(), span: Some(span) }
    }

    /// Reads the element of a literal, which may turn out to be a pattern.
    pub(super) fn parse_cover_element(&mut self, min_prec: u8) -> Result<Expression, ParseError> {
        self.cover_ok = true;
        let no_in = std::mem::replace(&mut self.no_in, false);
        let element = self.parse_expression_prec(min_prec);
        self.no_in = no_in;
        element
    }

    /// After the first expression of a `for` head: a shorthand initializer is fine only in a loop's pattern.
    pub(super) fn finish_cover_head(&mut self, expr: &Expression, loop_follows: bool) -> Result<(), ParseError> {
        match self.cover_init.take() {
            Some(span) if !(loop_follows && is_literal(expr)) => Err(self.shorthand_initializer_error(span)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    fn accepts(source: &str) -> bool {
        let Ok(script) = crate::frontend::Parser::new(source).parse() else { return false };
        crate::frontend::early_errors::check(&script).is_ok()
    }

    #[test]
    fn patterns_take_targets_defaults_and_nested_patterns() {
        for source in [
            "[a, b = 1, , ...c] = x;",
            "[a.b, c[0], {d} = {}, [e]] = x;",
            "({a, b = 1, c: d.e, [k]: f = 2, ...g.h} = x);",
            "[{a = 1}] = x;",
            "({p: {q = 1}} = x);",
            "for ({a = 1} of x) ;",
            "for ([a = 1, b.c] in x) ;",
            "for (a.b of x) ;",
            "[(a), (b.c)] = x;",
            "[...[a, b]] = x;",
            "({yield} = x);",
            "[x = y in z] = w;",
        ] {
            assert!(accepts(source), "{source}");
        }
    }

    #[test]
    fn invalid_patterns_are_early_errors() {
        for source in [
            "[...a, b] = x;",
            "[...a,] = x;",
            "[...a = 1] = x;",
            "({...a, b} = x);",
            "({...a,} = x);",
            "({...{b}} = x);",
            "[a += 1] = x;",
            "[(a = 1)] = x;",
            "[([a])] = x;",
            "({a: ({b})} = x);",
            "({a}) = x;",
            "[a?.b] = x;",
            "({a: b?.c} = x);",
            "[f()] = x;",
            "[1] = x;",
            "({get a() {}} = x);",
            "({a = 1});",
            "[{a = 1}];",
            "f({a = 1});",
            "({a = 1}).b;",
            "for ({a = 1};;) ;",
            "for ((a = 1) of x) ;",
            "'use strict'; for (f() of x) ;",
            "'use strict'; for (f() in x) ;",
            "'use strict'; [eval] = x;",
            "'use strict'; ({arguments} = x);",
            "'use strict'; for ([eval] of x) ;",
            "({ \\u0062reak } = x);",
        ] {
            assert!(!accepts(source), "{source}");
        }
    }

    #[test]
    fn assignment_targets_are_simple_or_patterns() {
        for source in ["a?.b.c = 1;", "f()`` = 1;", "o.f()`` = 1;", "() => ({}) = 1;", "f() &&= 1;", "(f()) ||= 1;", "a?.b++;", "++a?.b;", "x\n++\n"] {
            assert!(!accepts(source), "{source}");
        }
        for source in ["for (f() of x) ;", "for (f() in x) ;", "(a?.b).c = 1;", "(a.b) = 1;", "f() = 1;", "f() += 1;", "x\n++y"] {
            assert!(accepts(source), "{source}");
        }
    }
}
