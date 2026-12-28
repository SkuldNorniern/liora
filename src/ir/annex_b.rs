//! The function declarations in blocks of sloppy function code that also bind a `var` of their
//! name in the function (B.3.2.1), which is every one that a `var` could replace without an early
//! error.

use crate::frontend::ast::*;

/// Those declarations, by name and node in the function body `body`.
pub fn functions(body: &Statement) -> Vec<(String, NodeId)> {
    let mut found = Vec::new();
    match body {
        Statement::Block(block) => {
            let lexical = lexical_names(&block.body, false);
            for statement in &block.body {
                walk(statement, &lexical, false, &mut found);
            }
        }
        other => walk(other, &[], false, &mut found),
    }
    found
}

fn lexical_names(statements: &[Statement], with_functions: bool) -> Vec<String> {
    let mut names = Vec::new();
    for statement in statements {
        match statement {
            Statement::LetDecl(LetDeclStmt { declarations, .. }) | Statement::ConstDecl(ConstDeclStmt { declarations, .. }) => {
                for declaration in declarations {
                    names.extend(declaration.binding.names().into_iter().map(str::to_string));
                }
            }
            Statement::ClassDecl(class) => names.push(class.name.clone()),
            Statement::FunctionDecl(function) if with_functions => names.push(function.name.clone()),
            _ => {}
        }
    }
    names
}

/// A statement list that is a scope of its own: a declaration in it may not clash with a `let`
/// of its own, and one in a scope inside may not clash with a function of it, either.
fn walk_lists(lists: &[&[Statement]], lexical: &[String], found: &mut Vec<(String, NodeId)>) {
    let mut own = lexical.to_vec();
    for statements in lists {
        own.extend(lexical_names(statements, false));
    }
    let mut inner = own.clone();
    for statements in lists {
        inner.extend(statements.iter().filter_map(|statement| match statement {
            Statement::FunctionDecl(function) => Some(function.name.clone()),
            _ => None,
        }));
    }
    for statement in lists.iter().flat_map(|statements| statements.iter()) {
        match statement {
            Statement::FunctionDecl(_) => walk(statement, &own, true, found),
            other => walk(other, &inner, true, found),
        }
    }
}

/// `lexical`: the names the enclosing blocks declare. `nested`: `statement` is inside a block.
fn walk(statement: &Statement, lexical: &[String], nested: bool, found: &mut Vec<(String, NodeId)>) {
    match statement {
        Statement::FunctionDecl(function) if nested && !function.is_generator && !function.is_async => {
            if !lexical.contains(&function.name) {
                found.push((function.name.clone(), function.id));
            }
        }
        Statement::Block(block) => walk_lists(&[block.body.as_slice()], lexical, found),
        Statement::Labeled(labeled) if !matches!(labeled.body.as_ref(), Statement::FunctionDecl(_)) => walk(&labeled.body, lexical, nested, found),
        Statement::If(branches) => {
            walk(&branches.then_branch, lexical, true, found);
            if let Some(other) = &branches.else_branch {
                walk(other, lexical, true, found);
            }
        }
        Statement::With(with) => walk(&with.body, lexical, nested, found),
        Statement::While(looping) => walk(&looping.body, lexical, nested, found),
        Statement::DoWhile(looping) => walk(&looping.body, lexical, nested, found),
        Statement::For(looping) => {
            let mut inner = lexical.to_vec();
            if let Some(init) = &looping.init {
                inner.extend(lexical_names(std::slice::from_ref(init.as_ref()), false));
            }
            walk(&looping.body, &inner, nested, found);
        }
        Statement::ForIn(ForInStmt { left, body, .. }) | Statement::ForOf(ForOfStmt { left, body, .. }) => {
            let mut inner = lexical.to_vec();
            match left {
                ForInOfLeft::LetDecl(name) | ForInOfLeft::ConstDecl(name) => inner.push(name.clone()),
                ForInOfLeft::LetBinding(binding) | ForInOfLeft::ConstBinding(binding) => inner.extend(binding.names().into_iter().map(str::to_string)),
                _ => {}
            }
            walk(body, &inner, nested, found);
        }
        Statement::Try(attempt) => {
            walk(&attempt.body, lexical, nested, found);
            if let Some(catch_body) = &attempt.catch_body {
                walk(catch_body, lexical, nested, found);
            }
            if let Some(finally_body) = &attempt.finally_body {
                walk(finally_body, lexical, nested, found);
            }
        }
        Statement::Switch(switch) => {
            let lists: Vec<&[Statement]> = switch.cases.iter().map(|case| case.body.as_slice()).collect();
            walk_lists(&lists, lexical, found);
        }
        _ => {}
    }
}
