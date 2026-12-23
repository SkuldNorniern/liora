//! Function constructor: new Function(arg1, arg2, ..., body) - creates function from string.
//! Uses eval internally. Last argument is body, preceding are param names.
//! Returns Value::DynamicFunction so the created function can be invoked in the caller's context.
use crate::runtime::JsStr;

use super::{BuiltinContext, BuiltinError, error, html_comments, to_prop_key};
use super::native_call::{Hint, NativeStep, needs_to_primitive, to_primitive};
use crate::frontend::{Parser, check_early_errors};
use crate::ir::{hir_to_bytecode, script_to_hir};
use crate::runtime::Value;
use crate::vm::{Completion, Program, interpret_program_with_heap};
use std::collections::{HashMap, HashSet};

fn syntax_error(reason: impl std::fmt::Display, heap: &mut crate::runtime::Heap) -> BuiltinError {
    let reason = reason.to_string();
    let line = reason.lines().next().unwrap_or_default().to_string();
    BuiltinError::Throw(error::syntax_error(&[Value::String(JsStr::from(line))], heap))
}

fn invalid_function_syntax_error(heap: &mut crate::runtime::Heap) -> BuiltinError {
    BuiltinError::Throw(error::syntax_error(
        &[Value::String(JsStr::from("Invalid function body".to_string()))],
        heap,
    ))
}

fn body_has_use_strict_directive(function_body: &str) -> bool {
    let trimmed = function_body.trim_start();
    trimmed.starts_with("\"use strict\"") || trimmed.starts_with("'use strict'")
}

fn has_duplicate_parameters(parameter_list: &str) -> bool {
    let mut seen = HashSet::new();
    for parameter_name in parameter_list.split(',').map(|p| p.trim()) {
        if parameter_name.is_empty() {
            continue;
        }
        if !seen.insert(parameter_name.to_string()) {
            return true;
        }
    }
    false
}

fn sanitize_duplicate_parameters(parameter_list: &str) -> String {
    let mut seen_counts: HashMap<String, usize> = HashMap::new();
    let mut sanitized = Vec::new();

    for parameter_name in parameter_list.split(',').map(|p| p.trim()) {
        if parameter_name.is_empty() {
            continue;
        }
        let count = seen_counts.entry(parameter_name.to_string()).or_insert(0);
        let effective_name = if *count == 0 {
            parameter_name.to_string()
        } else {
            format!("{}__dup{}", parameter_name, *count)
        };
        *count += 1;
        sanitized.push(effective_name);
    }

    sanitized.join(", ")
}

fn init_dynamic_function_metadata(
    dynamic_index: usize,
    parameter_count: usize,
    ctx: &mut BuiltinContext,
) {
    ctx.heap.set_dynamic_function_prop(
        dynamic_index,
        "name",
        Value::String(JsStr::from("anonymous".to_string())),
    );
    let clamped_length = parameter_count.min(i32::MAX as usize) as i32;
    ctx.heap
        .set_dynamic_function_prop(dynamic_index, "length", Value::Int(clamped_length));
}

/// Functions inside the new one outlive the program that makes it: their
/// chunks go on the heap and every reference names those copies.
fn keep_functions(funcs: &[crate::ir::HirFunction], chunks: &mut [crate::ir::BytecodeChunk], entry: usize, heap: &mut crate::runtime::Heap) {
    let start = heap.dynamic_chunks.len();
    let mut kept = HashMap::new();
    for (index, function) in funcs.iter().enumerate() {
        if index == entry || function.name.as_deref() == Some("__init__") {
            continue;
        }
        let dynamic_index = heap.dynamic_chunks.len();
        heap.dynamic_chunks.push(std::rc::Rc::new(chunks[index].clone()));
        heap.dynamic_captures.resize(dynamic_index + 1, Vec::new());
        kept.insert(index, dynamic_index);
        if let Some(name) = &function.name {
            heap.set_dynamic_function_prop(dynamic_index, "name", Value::String(JsStr::from(name.clone())));
        }
    }
    let rewrite = |chunk: &mut crate::ir::BytecodeChunk| {
        for constant in &mut chunk.constants {
            if let crate::ir::ConstEntry::Function(index) = constant
                && let Some(dynamic_index) = kept.get(index)
            {
                *constant = crate::ir::ConstEntry::DynamicFunction(*dynamic_index);
            }
        }
    };
    chunks.iter_mut().for_each(rewrite);
    heap.dynamic_chunks[start..].iter_mut().for_each(|chunk| rewrite(std::rc::Rc::make_mut(chunk)));
}

pub fn function_constructor(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    let actual: &[Value] = if !args.is_empty() && args.last().is_some_and(|v| v.is_object()) {
        &args[..args.len() - 1]
    } else {
        args
    };
    if let Some(index) = actual.iter().position(|value| needs_to_primitive(value, ctx.heap)) {
        let mut converted = actual.to_vec();
        let step = to_primitive(actual[index].clone(), Hint::String, ctx.heap, Box::new(move |text, _| {
            converted[index] = text;
            NativeStep::Call {
                callee: Value::Builtin(super::resolve("Global", "Function").unwrap_or_default()),
                this_arg: Value::Undefined,
                args: converted,
                then: Box::new(|function, _| NativeStep::Done(function)),
            }
        }));
        return super::native_call::run(step, ctx.heap);
    }
    if actual.is_empty() {
        let wrapped = "function main() { return (function() {}); }\n";
        let script = Parser::new(wrapped)
            .parse()
            .map_err(|_| invalid_function_syntax_error(ctx.heap))?;
        let funcs = script_to_hir(&script).map_err(|_| invalid_function_syntax_error(ctx.heap))?;
        let entry = funcs.iter().position(|f| f.name.as_deref() == Some("main"));
        let entry = match entry {
            Some(i) => i,
            None => return Ok(Value::Undefined),
        };
        let mut chunks: Vec<_> = funcs.iter().map(|f| hir_to_bytecode(f).chunk).collect();
        crate::ir::bytecode::attach_source(chunks.iter_mut(), &std::rc::Rc::from(&wrapped[..]));
        let global_funcs: Vec<(String, usize)> = funcs
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.name
                    .as_ref()
                    .filter(|n| *n != "__init__")
                    .map(|n| (n.clone(), i))
            })
            .collect();
        let program = Program {
            chunks: std::rc::Rc::new(crate::vm::ChunkTable::from(chunks.clone())),
            entry,
            init_entry: None,
            global_funcs,
            shared_chunks: Default::default(),        };
        let parameter_count = 0usize;
        return match interpret_program_with_heap(
            &program, ctx.heap, false, None, false, false, None,
        ) {
            Ok(Completion::Return(v)) => {
                if let Value::DynamicFunction(fresh) = v {
                    init_dynamic_function_metadata(fresh, parameter_count, ctx);
                    return Ok(v);
                }
            if let Value::Function(inner_idx) = v
                    && let Some(inner_chunk) = program.chunks.get(inner_idx)
                {
                    ctx.heap.dynamic_chunks.push(std::rc::Rc::new(inner_chunk.clone()));
                    ctx.heap.dynamic_captures.push(Vec::new());
                    let dynamic_index = ctx.heap.dynamic_chunks.len() - 1;
                    init_dynamic_function_metadata(dynamic_index, parameter_count, ctx);
                    return Ok(Value::DynamicFunction(dynamic_index));
                }
                Ok(v)
            }
            Ok(Completion::Throw(v)) => Err(BuiltinError::Throw(v)),
            Ok(Completion::Normal(v)) => Ok(v),
            Err(e) => Err(BuiltinError::Throw(Value::String(JsStr::from(e.to_string())))),
        };
    }
    let body = html_comments::normalize_function_constructor_source(
        &to_prop_key(actual.last().unwrap()),
        true,
        "//",
    );
    let params: Vec<String> = actual[..actual.len().saturating_sub(1)]
        .iter()
        .map(|v| {
            html_comments::normalize_function_constructor_source(&to_prop_key(v), false, "/**/")
        })
        .collect();
    let param_list = params.join(", ");
    let duplicate_parameters = has_duplicate_parameters(&param_list);
    let strict_body = body_has_use_strict_directive(&body);
    if duplicate_parameters && strict_body {
        return Err(invalid_function_syntax_error(ctx.heap));
    }
    let effective_param_list = if duplicate_parameters {
        sanitize_duplicate_parameters(&param_list)
    } else {
        param_list.clone()
    };
    let wrapped = format!(
        "function main() {{ return (function({}) {{\n{}\n}}); }}\n",
        effective_param_list, body
    );
    let script = match Parser::new(&wrapped).parse() {
        Ok(s) => s,
        Err(error) => return Err(syntax_error(error, ctx.heap)),
    };
    if let Err(errors) = check_early_errors(&script) {
        let error = errors.first().map(|error| error.message.clone()).unwrap_or_default();
        return Err(syntax_error(error, ctx.heap));
    }
    let funcs = match script_to_hir(&script) {
        Ok(f) => f,
        Err(error) => return Err(syntax_error(error, ctx.heap)),
    };
    let entry = funcs.iter().position(|f| f.name.as_deref() == Some("main"));
    let entry = match entry {
        Some(i) => i,
        None => return Ok(Value::Undefined),
    };
    let mut chunks: Vec<_> = funcs.iter().map(|f| hir_to_bytecode(f).chunk).collect();
    let text: std::rc::Rc<str> = std::rc::Rc::from(&wrapped[..]);
    crate::ir::bytecode::attach_source(chunks.iter_mut(), &text);
    // Frames in code made by the Function constructor name it; its body starts on line 2 of the wrapper.
    for chunk in &chunks {
        if let Some(source_text) = chunk.source_span.as_ref().and_then(|s| s.text.clone()) {
            ctx.heap.script_names_by_text.insert(std::rc::Rc::as_ptr(&source_text) as *const u8 as usize, ("new Function".to_string(), 1));
            ctx.heap.keep_script_text(source_text);
        }
    }
    ctx.heap.keep_script_text(text);
    keep_functions(&funcs, &mut chunks, entry, ctx.heap);
    let global_funcs: Vec<(String, usize)> = funcs
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            f.name
                .as_ref()
                .filter(|n| *n != "__init__")
                .map(|n| (n.clone(), i))
        })
        .collect();
    let program = Program {
        chunks: std::rc::Rc::new(crate::vm::ChunkTable::from(chunks)),
        entry,
        init_entry: None,
        global_funcs,
        shared_chunks: Default::default(),    };
    let parameter_count = params.len();
    match interpret_program_with_heap(&program, ctx.heap, false, None, false, false, None) {
        Ok(Completion::Return(v)) => {
            if let Value::DynamicFunction(fresh) = v {
                init_dynamic_function_metadata(fresh, parameter_count, ctx);
                return Ok(v);
            }
            if let Value::Function(inner_idx) = v
                && let Some(inner_chunk) = program.chunks.get(inner_idx)
            {
                ctx.heap.dynamic_chunks.push(std::rc::Rc::new(inner_chunk.clone()));
                ctx.heap.dynamic_captures.push(Vec::new());
                let dynamic_index = ctx.heap.dynamic_chunks.len() - 1;
                init_dynamic_function_metadata(dynamic_index, parameter_count, ctx);
                return Ok(Value::DynamicFunction(dynamic_index));
            }
            Ok(v)
        }
        Ok(Completion::Throw(v)) => Err(BuiltinError::Throw(v)),
        Ok(Completion::Normal(v)) => Ok(v),
        Err(e) => Err(BuiltinError::Throw(Value::String(JsStr::from(e.to_string())))),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn function_constructor_sets_name_and_length() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { var f = Function('a', 'b', 'return a + b;'); return f.name + ':' + f.length; }",
        )
        .expect("run");
        assert_eq!(result, "anonymous:2");
    }

    #[test]
    fn function_constructor_keeps_inner_functions() {
        let result = crate::driver::Driver::run_to_string(
            r#"function main() {
                var f = Function(["_", "k"], "return function (o) { var s = ''; function p(x) { s += x; } with (o) { p(_.up(a)); } return s + k; }");
                return f({ up: function (t) { return t + "!"; } }, 7)({ a: "hi" });
            }"#,
        )
        .expect("run");
        assert_eq!(result, "hi!7");
    }

    #[test]
    fn function_constructor_default_length_is_zero() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { var f = Function('return 1;'); return f.name + ':' + f.length; }",
        )
        .expect("run");
        assert_eq!(result, "anonymous:0");
    }
}
