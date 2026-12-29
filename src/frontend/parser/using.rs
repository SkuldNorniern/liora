//! `using` and `await using` declarations, read as `const` bindings whose values join a stack of
//! resources that a `try`/`finally` around the rest of the scope disposes.

use super::*;
use crate::fast_hash::HashMap;

pub(super) const STACK: &str = "%using";

#[derive(Default)]
pub(super) struct Using {
    /// The `const` statements that are `using` declarations, and whether each is `await using`.
    decls: HashMap<u32, bool>,
    pub(super) seen: u32,
    /// Statements read next may not be `using` declarations (script top level, `case` clauses).
    pub(super) forbidden: bool,
    /// The block read next is the body of a script's wrapper function.
    pub(super) wrapper_body: bool,
    /// Inside an arrow function in a static block, where `await` names a binding.
    pub(super) arrow_awaits: bool,
}

impl Parser {
    fn word_at(&self, at: usize, word: &str) -> bool {
        self.tokens.get(at).is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == word && !self.token_is_escaped(t))
    }

    fn binding_name_at(&self, at: usize) -> bool {
        self.tokens.get(at).is_some_and(|t| matches!(t.token_type, TokenType::Identifier | TokenType::Yield | TokenType::Await | TokenType::Async)) && !self.line_break_before(at)
    }

    /// Whether a `using` declaration starts here: `using x`, or `await using x` in async code.
    pub(super) fn using_ahead(&self) -> Option<bool> {
        if self.word_at(self.pos, "using") && self.binding_name_at(self.pos + 1) {
            return Some(false);
        }
        let awaits = self.async_depth > 0 && self.current().is_some_and(|t| t.token_type == TokenType::Await);
        (awaits && self.word_at(self.pos + 1, "using") && !self.line_break_before(self.pos + 1) && self.binding_name_at(self.pos + 2)).then_some(true)
    }

    /// The same in a `for` head, where `using of` is a declaration only before `=`.
    pub(super) fn for_using_ahead(&self) -> Option<bool> {
        let ahead = self.using_ahead()?;
        if ahead {
            return Some(true);
        }
        let of_next = self.word_at(self.pos + 1, "of");
        (!of_next || self.tokens.get(self.pos + 2).is_some_and(|t| t.token_type == TokenType::Assign)).then_some(false)
    }

    pub(super) fn parse_using_decl(&mut self, is_await: bool, in_head: bool) -> Result<Statement, ParseError> {
        let start = self.current().map(|t| t.span).unwrap_or_else(|| Span::point(crate::diagnostics::Position::start()));
        if is_await {
            self.advance();
        }
        self.advance();
        let id = self.next_id();
        let declarations = self.parse_declarators_with_options(false)?;
        let is_of = in_head && self.current().is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == "of");
        for declaration in &declarations {
            if !matches!(declaration.binding, Binding::Ident(_)) {
                return Err(ParseError { code: ErrorCode::ParseForInOfDecl, message: "a using declaration binds identifiers".to_string(), span: Some(declaration.span) });
            }
            if declaration.init.is_none() && !(is_of && declarations.len() == 1) {
                return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "missing initializer in using declaration".to_string(), span: Some(declaration.span) });
            }
        }
        if !in_head {
            self.end_statement()?;
        }
        let span = declarations.last().map(|d| start.merge(d.span)).unwrap_or(start);
        self.using.seen += 1;
        self.using.decls.insert(id.0, is_await);
        Ok(Statement::ConstDecl(ConstDeclStmt { id, span, declarations }))
    }

    fn name_expr(&mut self, name: &str, span: Span) -> Expression {
        Expression::Identifier(IdentifierExpr { id: self.next_id(), span, name: name.to_string() })
    }

    fn open_call(&mut self, helper: &str, args: Vec<Expression>, span: Span) -> Expression {
        let callee = self.name_expr(helper, span);
        Expression::Call(CallExpr { id: self.next_id(), span, callee: Box::new(callee), args: args.into_iter().map(CallArg::Expr).collect(), optional: false })
    }

    fn helper_call(&mut self, helper: &str, mut args: Vec<Expression>, span: Span) -> Expression {
        args.insert(0, self.name_expr(STACK, span));
        self.open_call(helper, args, span)
    }

    fn hidden_const(&mut self, name: &str, init: Expression, span: Span) -> Statement {
        let declarator = VarDeclarator { id: self.next_id(), span, binding: Binding::Ident(name.to_string()), init: Some(Box::new(init)) };
        Statement::ConstDecl(ConstDeclStmt { id: self.next_id(), span, declarations: vec![declarator] })
    }

    fn block_of(&mut self, body: Vec<Statement>, span: Span) -> Statement {
        Statement::Block(BlockStmt { id: self.next_id(), span, body })
    }

    /// The `const` of a `using` declaration with a step after each binding that puts it on the stack.
    fn push_resources(&mut self, mut decl: ConstDeclStmt, is_await: bool) -> Statement {
        let span = decl.span;
        let mut declarations = Vec::new();
        for declaration in std::mem::take(&mut decl.declarations) {
            let Binding::Ident(name) = &declaration.binding else { unreachable!("using declarations bind identifiers") };
            let value = self.name_expr(name, span);
            let hint = Expression::Literal(LiteralExpr { id: self.next_id(), span, value: LiteralValue::Int(i64::from(is_await)), legacy_octal: false });
            let call = self.helper_call("__liora_using_add", vec![value, hint], span);
            self.using.seen += 1;
            let hidden = format!("%added{}", self.using.seen);
            declarations.push(declaration);
            declarations.push(VarDeclarator { id: self.next_id(), span, binding: Binding::Ident(hidden), init: Some(Box::new(call)) });
        }
        decl.declarations = declarations;
        Statement::ConstDecl(decl)
    }

    /// `rest` run with a stack of resources, which is disposed when it ends in any way.
    fn with_stack(&mut self, rest: Vec<Statement>, is_await: bool, span: Span) -> Vec<Statement> {
        let open = self.open_call("__liora_using_open", Vec::new(), span);
        let opened = self.hidden_const(STACK, open, span);
        let caught = self.name_expr("%caught", span);
        let failed = self.helper_call("__liora_using_fail", vec![caught], span);
        let failed = self.hidden_const("%failed", failed, span);
        let catch_body = self.block_of(vec![failed], span);
        let close = self.helper_call(if is_await { "__liora_using_close_async" } else { "__liora_using_close" }, Vec::new(), span);
        let mut closing = vec![self.hidden_const("%closing", close, span)];
        if is_await {
            let left = self.name_expr("%closing", span);
            let argument = Box::new(self.name_expr("%closing", span));
            let right = Expression::Await(AwaitExpr { id: self.next_id(), span, argument });
            let both = Expression::Binary(BinaryExpr { id: self.next_id(), span, op: BinaryOp::LogicalAnd, left: Box::new(left), right: Box::new(right) });
            closing.push(Statement::Expression(ExpressionStmt { id: self.next_id(), span, expression: Box::new(both) }));
        }
        let finally_body = self.block_of(closing, span);
        let body = self.block_of(rest, span);
        let guarded = Statement::Try(TryStmt { id: self.next_id(), span, body: Box::new(body), catch_param: Some("%caught".to_string()), catch_body: Some(Box::new(catch_body)), finally_body: Some(Box::new(finally_body)) });
        vec![opened, guarded]
    }

    fn is_using_decl(&self, statement: &Statement) -> Option<bool> {
        match statement {
            Statement::ConstDecl(decl) => self.using.decls.get(&decl.id.0).copied(),
            _ => None,
        }
    }

    /// The statements of a block or function body, with its `using` declarations in effect.
    pub(super) fn dispose_scope(&mut self, body: Vec<Statement>, seen_before: u32, span: Span) -> Vec<Statement> {
        if self.using.seen == seen_before || !body.iter().any(|statement| self.is_using_decl(statement).is_some()) {
            return body;
        }
        let directives = body.iter().take_while(|s| matches!(s, Statement::Expression(e) if matches!(e.expression.as_ref(), Expression::Literal(LiteralExpr { value: LiteralValue::String(_), .. })))).count();
        let mut head = body;
        let rest = head.split_off(directives);
        let mut any_await = false;
        let mut changed = Vec::with_capacity(rest.len());
        for statement in rest {
            match self.is_using_decl(&statement) {
                Some(is_await) => {
                    any_await |= is_await;
                    let Statement::ConstDecl(decl) = statement else { unreachable!() };
                    changed.push(self.push_resources(decl, is_await));
                }
                None => changed.push(statement),
            }
        }
        head.extend(self.with_stack(changed, any_await, span));
        head
    }

    /// The body of a `for` loop whose head declares `using` bindings: they join the stack for one iteration.
    pub(super) fn dispose_iteration(&mut self, name: &str, is_await: bool, body: Statement, span: Span) -> Statement {
        let value = self.name_expr(name, span);
        let hint = Expression::Literal(LiteralExpr { id: self.next_id(), span, value: LiteralValue::Int(i64::from(is_await)), legacy_octal: false });
        let add = self.helper_call("__liora_using_add", vec![value, hint], span);
        self.using.seen += 1;
        let added = self.hidden_const(&format!("%added{}", self.using.seen), add, span);
        let list = self.with_stack(vec![added, body], is_await, span);
        self.block_of(list, span)
    }

    /// A `for (using ...;;)` statement: the declaration encloses the loop.
    pub(super) fn dispose_loop(&mut self, decl: Statement, is_await: bool, looped: Statement, span: Span) -> Statement {
        let Statement::ConstDecl(decl) = decl else { unreachable!("a using head is a const declaration") };
        let decl = self.push_resources(decl, is_await);
        let list = self.with_stack(vec![decl, looped], is_await, span);
        self.block_of(list, span)
    }

    /// A module body from its first `using` declaration on, in effect until the module ends.
    pub(super) fn dispose_module(&mut self, items: Vec<ModuleItem>, span: Span) -> Result<Vec<ModuleItem>, ParseError> {
        let Some(first) = items.iter().position(|item| matches!(item, ModuleItem::Statement(s) if self.is_using_decl(s).is_some())) else { return Ok(items) };
        let mut kept = items;
        let tail = kept.split_off(first);
        let mut statements = Vec::new();
        for item in tail {
            match item {
                ModuleItem::Statement(statement) => statements.push(statement),
                _ => return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "an import or export may not follow a using declaration".to_string(), span: Some(span) }),
            }
        }
        let any_await = statements.iter().any(|s| self.is_using_decl(s) == Some(true));
        let mut changed = Vec::with_capacity(statements.len());
        for statement in statements {
            match self.is_using_decl(&statement) {
                Some(is_await) => {
                    let Statement::ConstDecl(decl) = statement else { unreachable!() };
                    changed.push(self.push_resources(decl, is_await));
                }
                None => changed.push(statement),
            }
        }
        kept.extend(self.with_stack(changed, any_await, span).into_iter().map(ModuleItem::Statement));
        Ok(kept)
    }

    pub(super) fn parse_for_using(&mut self, start: Span, id: NodeId, is_for_await: bool, is_await: bool) -> Result<Statement, ParseError> {
        let decl = self.parse_using_decl(is_await, true)?;
        let Statement::ConstDecl(declared) = &decl else { unreachable!("a using head is a const declaration") };
        if self.current().is_some_and(|t| t.token_type == TokenType::In) {
            return Err(ParseError { code: ErrorCode::ParseForInOfDecl, message: "a using declaration cannot head a for-in loop".to_string(), span: Some(start) });
        }
        if self.current().is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == "of") {
            let [declarator] = declared.declarations.as_slice() else {
                return Err(ParseError { code: ErrorCode::ParseForInOfDecl, message: "for-of requires single declaration".to_string(), span: Some(start) });
            };
            let Binding::Ident(name) = &declarator.binding else { unreachable!("using declarations bind identifiers") };
            if declarator.init.is_some() {
                return Err(ParseError { code: ErrorCode::ParseForInOfDecl, message: "for-of declaration cannot have initializer".to_string(), span: Some(declarator.span) });
            }
            let name = name.clone();
            self.advance();
            let right = Box::new(self.parse_assignment_expression_allow_in()?);
            self.expect(TokenType::RightParen)?;
            let body = self.parse_substatement()?;
            let span = start.merge(body.span());
            let body = self.dispose_iteration(&name, is_await, body, span);
            return Ok(Statement::ForOf(ForOfStmt { id, span, is_await: is_for_await, left: ForInOfLeft::ConstDecl(name), right, body: Box::new(body) }));
        }
        if is_for_await {
            return Err(ParseError { code: ErrorCode::ParseForInOfDecl, message: "for await (...) requires an 'of' loop".to_string(), span: Some(start) });
        }
        if let Some(missing) = declared.declarations.iter().find(|d| d.init.is_none()) {
            return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "missing initializer in using declaration".to_string(), span: Some(missing.span) });
        }
        self.expect(TokenType::Semicolon)?;
        let condition = if self.current().is_some_and(|t| t.token_type == TokenType::Semicolon) { None } else { Some(Box::new(self.parse_expression()?)) };
        self.expect(TokenType::Semicolon)?;
        let update = if self.current().is_some_and(|t| t.token_type == TokenType::RightParen) { None } else { Some(Box::new(self.parse_expression()?)) };
        self.expect(TokenType::RightParen)?;
        let body = Box::new(self.parse_substatement()?);
        let span = start.merge(body.span());
        let looped = Statement::For(ForStmt { id, span, init: None, condition, update, body });
        Ok(self.dispose_loop(decl, is_await, looped, span))
    }
}
