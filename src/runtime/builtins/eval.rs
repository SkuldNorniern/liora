//! eval(x) - Execute code string in global scope. Minimal implementation for test262.
use crate::runtime::JsStr;
use super::BuiltinContext;
use crate::frontend::Parser;
use crate::frontend::early_errors::{CheckOptions, check_with};
use crate::frontend::ast::{Statement, ReturnStmt};
use crate::ir::{ConstEntry, hir_to_bytecode, script_to_hir};
use crate::runtime::Value;
use crate::vm::{Completion, NestedCode, Program, interpret_program_with_heap};
use crate::fast_hash::HashMap;

pub fn eval(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, super::BuiltinError> {
    let direct = std::mem::take(&mut ctx.heap.direct_eval);
    let strict = std::mem::take(&mut ctx.heap.eval_strict) && direct;
    let code = match args.first() {
        None => return Ok(Value::Undefined),
        Some(Value::String(s)) => s.to_string(),
        Some(v) => return Ok(v.clone()),
    };
    let code = match code.strip_prefix("#!") {
        Some(rest) => format!("//{rest}"),
        None => code,
    };
    ctx.heap.note_source(&code);
    let wrapped = format!("function main() {{\n{}\n}}\n", code);
    let mut script = match Parser::new(&wrapped).parse() {
        Ok(s) => s,
        Err(_) => {
            return Err(super::BuiltinError::Throw(Value::String(
                JsStr::from("SyntaxError: Invalid eval code".to_string(),
            ))));
        }
    };
    if check_with(&script, CheckOptions { allow_unknown_private_names: true, strict }).is_err() {
        return Err(super::BuiltinError::Throw(Value::String(
            JsStr::from("SyntaxError: Invalid eval code".to_string(),
        ))));
    }
    // An indirect eval's declarations belong to the global object; a direct
    // eval's belong to the calling function (the interpreter sets the flag).
    if !direct
        && let Some(Statement::FunctionDecl(main)) = script.body.first_mut()
        && let Statement::Block(block) = std::rc::Rc::make_mut(&mut main.body)
    {
        let names = crate::realm::global_code::GlobalCode::rewrite(&mut block.body).names;
        let global = ctx.heap.global_object();
        for name in names {
            if !ctx.heap.object_has_property(global, &name) {
                ctx.heap.set_prop(global, &name, crate::runtime::Value::Undefined);
            }
        }
    }
    if let Some(Statement::FunctionDecl(main)) = script.body.first_mut()
        && let Statement::Block(body) = std::rc::Rc::make_mut(&mut main.body)
        && let Some(last) = body.body.last_mut()
        && let Statement::Expression(expr) = last
    {
        *last = Statement::Return(ReturnStmt {
            id: expr.id,
            span: expr.span,
            argument: Some(expr.expression.clone()),
        });
    }
    let funcs = match script_to_hir(&script) {
        Ok(f) => f,
        Err(_) => {
            return Err(super::BuiltinError::Throw(Value::String(
                JsStr::from("SyntaxError: Invalid eval code".to_string(),
            ))));
        }
    };
    let entry = funcs.iter().position(|f| f.name.as_deref() == Some("main"));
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

    let global_object_id = ctx.heap.global_object();
    let eval_scope_bindings = ctx.heap.eval_scope_bindings();
    let mut saved_globals: Vec<(String, Value)> = Vec::with_capacity(eval_scope_bindings.len());
    for (name, value) in &eval_scope_bindings {
        saved_globals.push((name.clone(), ctx.heap.get_global(name)));
        ctx.heap.set_prop(global_object_id, name, value.clone());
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
            if ctx.heap.dynamic_captures.len() <= dynamic_index {
                ctx.heap
                    .dynamic_captures
                    .resize(dynamic_index + 1, Box::default());
            }
            ctx.heap.dynamic_captures[dynamic_index] = Box::default();
            eval_function_map.insert(index, dynamic_index);

            if let Some(name) = function.name.as_ref() {
                ctx.heap.set_dynamic_function_prop(
                    dynamic_index,
                    "name",
                    Value::String(JsStr::from(name.clone())),
                );
                ctx.heap.set_prop(
                    global_object_id,
                    name,
                    Value::DynamicFunction(dynamic_index),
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
        ctx.heap.indirect_eval_this = !direct;
        match interpret_program_with_heap(&program, ctx.heap, false, None, false, false, None) {
            Ok(Completion::Return(v)) => Ok(v),
            Ok(Completion::Throw(v)) => Err(super::BuiltinError::Throw(v)),
            Ok(Completion::Normal(v)) => Ok(v),
            Err(e) => Err(super::BuiltinError::Throw(Value::String(JsStr::from(e.to_string())))),
        }
    })();

    let mut updated_scope_bindings: Vec<(String, Value)> =
        Vec::with_capacity(eval_scope_bindings.len());
    for (name, _) in &eval_scope_bindings {
        let value = ctx.heap.get_global(name);
        updated_scope_bindings.push((name.clone(), value));
    }
    ctx.heap.set_eval_scope_bindings(updated_scope_bindings);

    for (name, value) in saved_globals {
        ctx.heap.set_prop(global_object_id, &name, value);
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
