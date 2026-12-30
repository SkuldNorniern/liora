//! eval(x) - Execute code string in global scope. Minimal implementation for test262.
use crate::runtime::JsStr;
use super::BuiltinContext;
use crate::frontend::Parser;
use crate::frontend::early_errors::{CheckOptions, check_in_class};
use crate::frontend::ast::Statement;
use crate::ir::{ConstEntry, hir_to_bytecode};
use crate::runtime::Value;
use crate::vm::{Completion, NestedCode, Program, interpret_program_with_heap};
use crate::fast_hash::HashMap;

pub fn eval(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, super::BuiltinError> {
    let direct = std::mem::take(&mut ctx.heap.direct_eval);
    let strict = std::mem::take(&mut ctx.heap.eval_strict) && direct;
    let in_global = std::mem::take(&mut ctx.heap.eval_in_global);
    let flags = if direct { std::mem::take(&mut ctx.heap.eval_flags) } else { 0 };
    let lexical = if direct { std::mem::take(&mut ctx.heap.eval_lexical) } else { Vec::new() };
    let foreign = if direct { std::mem::take(&mut ctx.heap.eval_foreign) } else { Vec::new() };
    let fixed = if direct { std::mem::take(&mut ctx.heap.eval_fixed) } else { Vec::new() };
    run(args, ctx, if direct { Kind::Direct } else { Kind::Indirect }, strict, direct && in_global, flags, &lexical, &foreign, &fixed)
}

/// `$262.evalScript`: the text runs as a script of the realm.
pub fn eval_script(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, super::BuiltinError> {
    let source = if args.len() >= 2 { &args[1..] } else { args };
    run(source, ctx, Kind::Script, false, false, 0, &[], &[], &[])
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Direct,
    Indirect,
    Script,
}

/// Whether `return` appears in the statement outside any function: eval code is not a function body.
fn returns(statement: &Statement) -> bool {
    match statement {
        Statement::Return(_) => true,
        Statement::Block(block) => block.body.iter().any(returns),
        Statement::Labeled(labeled) => returns(&labeled.body),
        Statement::If(branches) => returns(&branches.then_branch) || branches.else_branch.as_deref().is_some_and(returns),
        Statement::With(with) => returns(&with.body),
        Statement::While(looping) => returns(&looping.body),
        Statement::DoWhile(looping) => returns(&looping.body),
        Statement::For(looping) => returns(&looping.body),
        Statement::ForIn(looping) => returns(&looping.body),
        Statement::ForOf(looping) => returns(&looping.body),
        Statement::Try(attempt) => returns(&attempt.body) || attempt.catch_body.as_deref().is_some_and(returns) || attempt.finally_body.as_deref().is_some_and(returns),
        Statement::Switch(switch) => switch.cases.iter().any(|case| case.body.iter().any(returns)),
        _ => false,
    }
}

/// Whether the eval code declares a variable or function of this name outside any function of its own.
fn declares_var(script: &crate::frontend::ast::Script, name: &str) -> bool {
    let Some(Statement::FunctionDecl(main)) = script.body.first() else { return false };
    let Statement::Block(block) = main.body.as_ref() else { return false };
    let mut names = crate::fast_hash::HashSet::default();
    block.body.iter().for_each(|statement| crate::realm::module::hoisted_names_of(statement, &mut names));
    names.contains(name)
}

/// A name of the calling function's scope, which the code of a direct eval reads and writes as a
/// global: where the realm's record has the name, that is where it goes.
fn scope_binding(heap: &crate::runtime::Heap, name: &str) -> Value {
    match heap.lexical_value(name) {
        Some(value) => value,
        None => heap.get_global(name),
    }
}

fn set_scope_binding(heap: &mut crate::runtime::Heap, name: &str, value: Value) {
    if heap.has_lexical_binding(name) {
        heap.initialize_lexical(name, value);
    } else {
        let global = heap.global_object();
        heap.set_prop(global, name, value);
    }
}

fn throw_error(ctx: &mut BuiltinContext, kind: &str, message: String) -> super::BuiltinError {
    ctx.heap.eval_refused = kind == "SyntaxError";
    let args = [Value::String(JsStr::from(message))];
    let error = match kind {
        "TypeError" => super::error::type_error(&args, ctx.heap),
        _ => super::error::syntax_error(&args, ctx.heap),
    };
    super::BuiltinError::Throw(error)
}

/// The variable object of the function whose direct eval this is, when the code declares into it.
fn eval_env_of(ctx: &BuiltinContext, kind: Kind, strict: bool, global: bool, script: &crate::frontend::ast::Script) -> Option<usize> {
    if kind != Kind::Direct || strict || global {
        return None;
    }
    if let Some(Statement::FunctionDecl(main)) = script.body.first()
        && let Statement::Block(block) = main.body.as_ref()
        && block.body.iter().take_while(|statement| matches!(statement, Statement::Expression(_))).any(crate::realm::is_use_strict_directive)
    {
        return None;
    }
    ctx.heap.eval_scope_bindings().into_iter().rev().find_map(|(name, value)| match value {
        Value::Object(id) if name == "%evalenv" => Some(id),
        _ => None,
    })
}

fn run(args: &[Value], ctx: &mut BuiltinContext, kind: Kind, strict: bool, in_global: bool, flags: u8, lexical: &[String], foreign: &[String], fixed: &[String]) -> Result<Value, super::BuiltinError> {
    let carrier = matches!(args.first(), Some(Value::String(s)) if s.has_lone());
    crate::runtime::js_str::lone::with_carrier_source(carrier, || run_source(args, ctx, kind, strict, in_global, flags, lexical, foreign, fixed))
}

fn run_source(args: &[Value], ctx: &mut BuiltinContext, kind: Kind, strict: bool, in_global: bool, flags: u8, lexical: &[String], foreign: &[String], fixed: &[String]) -> Result<Value, super::BuiltinError> {
    use crate::ir::bytecode::{EVAL_ARGUMENTS_BINDING, EVAL_IN_PARAMS, EVAL_SUPER_PROPERTY};
    let direct = kind == Kind::Direct;
    let global = !direct || in_global && flags & crate::ir::bytecode::EVAL_FIELD_VALUE == 0;
    let code = match args.first() {
        None => return Ok(Value::Undefined),
        Some(Value::String(s)) => s.carrier().into_owned(),
        Some(v) if kind == Kind::Script => v.to_string(),
        Some(v) => return Ok(v.clone()),
    };
    let code = match code.strip_prefix("#!") {
        Some(rest) => format!("//{rest}"),
        None => code,
    };
    ctx.heap.note_source(&code);
    let wrapper = if global { "__liora_script__" } else { "__liora_eval__" };
    let wrapped = format!("function {wrapper}() {{\n{}\n}}\n", code);
    let mut script = match Parser::new(&wrapped).parse() {
        Ok(s) => s,
        Err(_) => return Err(throw_error(ctx, "SyntaxError", "Invalid eval code".to_string())),
    };
    if let Some(Statement::FunctionDecl(main)) = script.body.first()
        && let Statement::Block(block) = main.body.as_ref()
        && block.body.iter().any(returns)
    {
        return Err(throw_error(ctx, "SyntaxError", "Illegal return statement".to_string()));
    }
    if strict
        && let Some(Statement::FunctionDecl(main)) = script.body.first_mut()
        && let Statement::Block(block) = std::rc::Rc::make_mut(&mut main.body)
    {
        let id = crate::frontend::ast::NodeId(1 << 31);
        let span = block.span;
        let directive = crate::frontend::ast::Expression::Literal(crate::frontend::ast::LiteralExpr { id, span, value: crate::frontend::ast::LiteralValue::String("use strict".to_string()), legacy_octal: false });
        block.body.insert(0, Statement::Expression(crate::frontend::ast::ExpressionStmt { id, span, expression: Box::new(directive) }));
    }
    let options = CheckOptions { strict, allow_super: flags & EVAL_SUPER_PROPERTY != 0, no_new_target: !direct || flags & crate::ir::bytecode::EVAL_NEW_TARGET == 0, in_field_value: direct && flags & crate::ir::bytecode::EVAL_FIELD_VALUE != 0 };
    let visible: Vec<String> = ctx.heap.eval_scope_bindings().into_iter().filter(|(name, _)| direct && crate::runtime::builtins::private_names::is_private_key(name)).map(|(name, _)| name).collect();
    if check_in_class(&script, options, visible).is_err() {
        return Err(throw_error(ctx, "SyntaxError", "Invalid eval code".to_string()));
    }
    if flags & EVAL_IN_PARAMS != 0 && flags & EVAL_ARGUMENTS_BINDING != 0 && !strict && declares_var(&script, "arguments") {
        return Err(throw_error(ctx, "SyntaxError", "Cannot declare 'arguments' in a parameter expression".to_string()));
    }
    // An indirect eval's declarations belong to the global object; a direct
    // eval's belong to the calling function (the interpreter sets the flag).
    if global
        && let Some(Statement::FunctionDecl(main)) = script.body.first_mut()
        && let Statement::Block(block) = std::rc::Rc::make_mut(&mut main.body)
        && (kind == Kind::Script || !strict && !block.body.iter().take_while(|statement| matches!(statement, Statement::Expression(_))).any(crate::realm::is_use_strict_directive))
    {
        let declared = crate::realm::global_code::GlobalCode::rewrite(&mut block.body, kind == Kind::Script).declared;
        if let Err(error) = ctx.heap.declare_script(&declared, kind != Kind::Script) {
            use crate::runtime::heap::global_lex::DeclareError;
            return Err(match error {
                DeclareError::Syntax(message) => throw_error(ctx, "SyntaxError", message),
                DeclareError::Type(message) => throw_error(ctx, "TypeError", message),
            });
        }
    }
    let env = eval_env_of(ctx, kind, strict, global, &script);
    if let Some(env) = env
        && let Some(Statement::FunctionDecl(main)) = script.body.first_mut()
        && let Statement::Block(block) = std::rc::Rc::make_mut(&mut main.body)
    {
        let declared = crate::realm::global_code::GlobalCode::rewrite(&mut block.body, false).declared;
        if let Some(name) = declared.vars.iter().chain(&declared.functions).find(|name| lexical.contains(name)) {
            return Err(throw_error(ctx, "SyntaxError", format!("Identifier '{name}' has already been declared")));
        }
        let locals: crate::fast_hash::HashSet<String> = ctx.heap.eval_scope_bindings().into_iter().map(|(name, _)| name).filter(|name| !foreign.contains(name)).collect();
        for name in declared.vars.iter().chain(&declared.functions).chain(&declared.annex_b) {
            if !locals.contains(name) && !ctx.heap.object_has_own_property(env, name) {
                use crate::runtime::heap::property_map::attr;
                ctx.heap.define_own_data(env, name, Value::Undefined, attr::WRITABLE | attr::ENUMERABLE | attr::CONFIGURABLE);
            }
        }
        let span = block.span;
        let id = crate::frontend::ast::NodeId(u32::MAX - 7);
        let object = Box::new(crate::frontend::ast::Expression::Identifier(crate::frontend::ast::IdentifierExpr { id, span, name: "%evalenv".to_string() }));
        let inner = crate::frontend::ast::BlockStmt { id, span, body: std::mem::take(&mut block.body) };
        let body = Box::new(Statement::Block(inner));
        block.body = vec![Statement::With(crate::frontend::ast::WithStmt { id, span, object, body })];
    }
    let funcs = match crate::ir::lower::script_to_hir_in(&script, flags, fixed) {
        Ok(f) => f,
        Err(_) => {
            ctx.heap.eval_refused = true;
            return Err(super::BuiltinError::Throw(Value::String(
                JsStr::from("SyntaxError: Invalid eval code".to_string(),
            ))));
        }
    };
    let entry = funcs.iter().position(|f| f.name.as_deref() == Some(wrapper));
    let entry = match entry {
        Some(i) => i,
        None => return Ok(Value::Undefined),
    };
    let mut chunks: Vec<_> = funcs
        .iter()
        .map(hir_to_bytecode)
        .map(|cf| cf.chunk)
        .collect();
    crate::ir::bytecode::attach_source(chunks.iter_mut(), &std::rc::Rc::from(&wrapped[..]));
    let init_entry = funcs
        .iter()
        .position(|function| function.name.as_deref() == Some("__init__"));

    let eval_scope_bindings = ctx.heap.eval_scope_bindings();
    let mut saved_globals: Vec<(String, Value)> = Vec::with_capacity(eval_scope_bindings.len());
    let mut absent: Vec<String> = Vec::new();
    for (name, value) in &eval_scope_bindings {
        if !ctx.heap.has_lexical_binding(name) && !ctx.heap.object_has_own_property(ctx.heap.global_object(), name) {
            absent.push(name.clone());
        }
        saved_globals.push((name.clone(), scope_binding(ctx.heap, name)));
        set_scope_binding(ctx.heap, name, value.clone());
    }

    ctx.heap.hold_outer(saved_globals.iter().map(|(_, value)| value.clone()));

    let mut eval_function_map: HashMap<usize, usize> = HashMap::default();
    let dynamic_start = ctx.heap.dynamic_chunks.len();

    let run_result = (|| {
        for (index, function) in funcs.iter().enumerate() {
            if index == entry {
                continue;
            }
            if function.name.as_deref() == Some("__init__") {
                continue;
            }
            let dynamic_index = ctx.heap.dynamic_chunks.len();
            ctx.heap.dynamic_chunks.push(std::rc::Rc::new(chunks[index].clone()));
            ctx.heap.note_function(dynamic_index);
            if ctx.heap.dynamic_captures.len() <= dynamic_index {
                ctx.heap
                    .dynamic_captures
                    .resize(dynamic_index + 1, Default::default());
            }
            ctx.heap.dynamic_captures[dynamic_index] = Default::default();
            eval_function_map.insert(index, dynamic_index);

            if let Some(name) = function.name.as_ref() {
                ctx.heap.set_dynamic_function_prop(
                    dynamic_index,
                    "name",
                    Value::String(JsStr::from(name.clone())),
                );
            }
        }

        // Functions made by this code outlive it (stored on objects, globals,
        // timers): they must name the heap's persistent copies, not this
        // temporary program's chunk indices.
        let mut chunks = chunks;
        let rewrite = |chunk: &mut crate::ir::BytecodeChunk| {
            for constant in &mut chunk.constants {
                if let ConstEntry::Function(index) = constant
                    && let Some(dynamic_index) = eval_function_map.get(index)
                {
                    *constant = ConstEntry::DynamicFunction(*dynamic_index);
                }
            }
        };
        chunks.iter_mut().for_each(rewrite);
        ctx.heap.dynamic_chunks[dynamic_start..].iter_mut().for_each(|chunk| rewrite(std::rc::Rc::make_mut(chunk)));
        let init = init_entry.map(|index| std::rc::Rc::new(std::mem::take(&mut chunks[index])));
        let entry = std::rc::Rc::new(std::mem::take(&mut chunks[entry]));
        let program = Program::nested(ctx.program, NestedCode { init, entry });
        ctx.heap.indirect_eval_this = global;
        match interpret_program_with_heap(&program, ctx.heap, false, None, false, false, None) {
            Ok(Completion::Return(v)) => Ok(v),
            Ok(Completion::Throw(v)) => Err(super::BuiltinError::Throw(v)),
            Ok(Completion::Normal(v)) => Ok(v),
            Err(e) => Err(super::BuiltinError::Throw(Value::String(JsStr::from(e.to_string())))),
        }
    })();

    ctx.heap.eval_refused = false;
    let mut updated_scope_bindings: Vec<(String, Value)> =
        Vec::with_capacity(eval_scope_bindings.len());
    for (name, _) in &eval_scope_bindings {
        let value = scope_binding(ctx.heap, name);
        updated_scope_bindings.push((name.clone(), value));
    }
    ctx.heap.set_eval_scope_bindings(updated_scope_bindings);

    for (name, value) in saved_globals {
        if absent.contains(&name) {
            let global = ctx.heap.global_object();
            ctx.heap.delete_prop(global, &name);
        } else {
            set_scope_binding(ctx.heap, &name, value);
        }
    }

    run_result
}

#[cfg(test)]
mod tests {
    #[test]
    fn eval_returns_final_expression_and_preserves_non_strings() {
        let result = crate::driver::Driver::run(
            "function main() { var object = {}; if (eval(object) !== object || eval(null) !== null || eval(7) !== 7) return 99; return eval('var x = 2; x + 3;'); }",
        ).expect("run");
        assert_eq!(result, 5);
    }

    /// Functions of the caller, run by eval code, stay the caller's: one of them that evals again,
    /// makes more functions or is made anew by a constructor finds its own.
    #[test]
    fn eval_code_calls_back_into_its_caller() {
        let result = crate::driver::Driver::run_to_string(
            r#"function main() {
                function pad0() { return 'pad0'; } function pad1() { return 'pad1'; } function pad2() { return 'pad2'; }
                function maker(n) { return function () { return 'made' + n; }; }
                globalThis.again = function (n) {
                    var inner = eval('maker(' + n + ')');
                    return (n ? again(n - 1) + ',' : '') + inner() + maker(n)() + (0, eval)('(function () { return 1; })')();
                };
                globalThis.kept = maker;
                var made = new Function('n', 'return kept(n)() + again(1);');
                var before = again;
                return [eval('var f = function () { return 5; }; again(2) + f()'), made(7), (0, eval)('kept(8)()'), before === again, pad0() + pad1() + pad2()].join(' ');
            }"#,
        )
        .expect("run");
        assert_eq!(result, "made0made01,made1made11,made2made215 made7made0made01,made1made11 made8 true pad0pad1pad2");
    }

    #[test]
    fn direct_eval_assignment_writes_back_local_binding() {
        let result =
            crate::driver::Driver::run("function main() { var x = 1; eval('x = 2;'); return x; }")
                .expect("run");
        assert_eq!(result, 2);
    }

    #[test]
    fn direct_eval_updates_local_function_reference() {
        let result = crate::driver::Driver::run(
            "function main() { var ref; (function() { eval('{ function f() { return 1; } } ref = f;'); })(); return ref === undefined; }",
        )
        .expect("run");
        assert_eq!(result, 0);
    }

    #[test]
    fn direct_eval_hoists_function_declaration_before_use() {
        let result = crate::driver::Driver::run(
            "function main() { var init; eval('init = f;{ function f() { return 2; } } function f() { return 1; }'); return init(); }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn escaped_eval_function_keeps_nested_function_references() {
        let result = crate::driver::Driver::run(
            "function main() { var ref; eval('function f() { function helper() { return 7; } return helper(); } ref = f;'); return ref(); }",
        ).expect("run");
        assert_eq!(result, 7);
    }

    #[test]
    fn escaped_eval_closure_keeps_its_captures() {
        let result = crate::driver::Driver::run(
            "function main() { var ref; eval('function make() { var x = 9; return function() { return x; }; } ref = make();'); return ref(); }",
        ).expect("run");
        assert_eq!(result, 9);
    }
}
