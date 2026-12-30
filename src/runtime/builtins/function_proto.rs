//! Function.prototype.call, bind, apply - required for propertyHelper and test262 harness.
//! call invokes builtins with explicit this. apply supports Function, Builtin, DynamicFunction.
use crate::runtime::JsStr;

use std::rc::Rc;

use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError, is_callable_value, to_length};
use crate::runtime::value::BoundFunction;
use crate::runtime::{Heap, Value};

fn type_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn callable_name(value: &Value, heap: &Heap) -> String {
    match value {
        Value::Builtin(id) => super::name(*id).to_string(),
        Value::BoundBuiltin(_, _, _) | Value::BoundFunction(_) => "bound".to_string(),
        Value::Function(function_index) => match heap.get_function_prop(*function_index, "name") {
            Value::String(name) => name.into(),
            _ => String::new(),
        },
        Value::DynamicFunction(dynamic_index) => {
            match heap.get_dynamic_function_prop(*dynamic_index, "name") {
                Value::String(name) => name.into(),
                _ => String::new(),
            }
        }
        Value::Object(object_id) => match heap.get_prop(*object_id, "name") {
            Value::String(name) => name.into(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

fn array_like_to_values(arr: &Value, heap: &Heap) -> Option<Vec<Value>> {
    let len = match arr {
        Value::Array(id) => heap.array_len(*id),
        Value::Object(id) => {
            let len_val = heap.get_prop(*id, "length");
            to_length(&len_val)
        }
        _ => return None,
    };
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let key = i.to_string();
        let val = match arr {
            Value::Array(id) => heap.get_array_prop(*id, &key),
            Value::Object(id) => heap.get_prop(*id, &key),
            _ => Value::Undefined,
        };
        out.push(val);
    }
    Some(out)
}

pub fn function_call(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if args.is_empty() {
        return Err(type_error(ctx.heap, "Function.prototype.call requires a callable this"));
    }
    let target = &args[0];
    let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
    let actual_args: Vec<Value> = args.iter().skip(2).cloned().collect();
    let mut call_args = vec![this_arg.clone()];
    call_args.extend(actual_args.iter().cloned());
    match target {
        Value::Builtin(builtin_id) => {
            let dispatch_args = if ctx.heap.builtin_takes_receiver(*builtin_id) { call_args } else { actual_args };
            super::dispatch(*builtin_id, &dispatch_args, ctx)
        }
        Value::Function(_)
        | Value::DynamicFunction(_)
        | Value::BoundFunction(_)
        | Value::BoundBuiltin(_, _, _) => Err(BuiltinError::Invoke {
            callee: target.clone(),
            this_arg,
            args: actual_args,
            new_object: None,
        }),
        Value::Object(_) if is_callable_value(target, ctx.heap) => Err(BuiltinError::Invoke {
            callee: target.clone(),
            this_arg,
            args: actual_args,
            new_object: None,
        }),
        _ => Err(type_error(ctx.heap, &format!("Function.prototype.call target must be callable (got {})", target.type_name_for_error()))),
    }
}

/// `Function.prototype[Symbol.hasInstance]`: OrdinaryHasInstance(this, value).
pub fn function_has_instance(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let constructor = args.first().cloned().unwrap_or(Value::Undefined);
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&constructor, ctx.heap) {
        return Ok(Value::Bool(false));
    }
    if let Value::BoundFunction(bound) = &constructor {
        return function_has_instance(&[bound.target.clone(), value], ctx);
    }
    if !native_call::is_object(&value) {
        return Ok(Value::Bool(false));
    }
    ctx.heap.settle_prototype(&constructor);
    let step = native_call::get_with(constructor.clone(), "prototype", ctx.heap, vec![value, constructor], after_prototype, |_, thrown, _| native_call::NativeStep::Throw(thrown));
    native_call::run(step, ctx.heap)
}

fn after_prototype(state: Vec<Value>, prototype: Value, heap: &mut crate::runtime::Heap) -> native_call::NativeStep {
    if super::proxy::is_proxy_object(&state[0], heap) {
        if !native_call::is_object(&prototype) {
            return native_call::NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Function has non-object prototype in instanceof check"))], heap));
        }
        let value = state.into_iter().next().unwrap_or(Value::Undefined);
        return super::instanceof::on_chain(value, prototype);
    }
    super::instanceof::with_prototype(state, prototype, heap)
}

/// The `caller` and `arguments` accessors of `Function.prototype`: a TypeError for strict and
/// other functions that have no such properties, undefined for sloppy ones.
pub fn restricted_property(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    let restricted = match &this {
        Value::Function(index) => ctx.program.and_then(|program| program.chunks.get(*index)).is_none_or(|chunk| chunk.is_strict || chunk.class_constructor || chunk.no_construct || chunk.is_async || chunk.is_generator),
        Value::DynamicFunction(index) => ctx.heap.dynamic_chunks.get(*index).is_none_or(|chunk| chunk.is_strict || chunk.class_constructor || chunk.no_construct || chunk.is_async || chunk.is_generator),
        Value::Builtin(_) | Value::BoundBuiltin(..) | Value::BoundFunction(_) => true,
        _ => true,
    };
    if restricted {
        return Err(type_error(ctx.heap, "'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them"));
    }
    Ok(Value::Undefined)
}

/// `Function.prototype()` itself: accepts anything and answers undefined.
pub fn prototype_call(_args: &[Value], _ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    Ok(Value::Undefined)
}

/// `call` and `apply`, which `super(...)` goes through to its parent constructor.
pub(crate) fn calls_its_target(builtin: u32) -> bool {
    static IDS: std::sync::LazyLock<[Option<u32>; 3]> = std::sync::LazyLock::new(|| [("Function", "call"), ("Function", "apply"), ("Reflect", "apply")].map(|(category, name)| super::resolve(category, name)));
    IDS.contains(&Some(builtin))
}

pub fn function_apply(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if args.is_empty() {
        return Err(type_error(ctx.heap, "Function.prototype.apply requires a callable this"));
    }
    let target = &args[0];
    let is_callable = is_callable_value(target, ctx.heap);
    if !is_callable {
        return Err(type_error(ctx.heap, &format!("Function.prototype.apply target is not callable (got {})", target.type_name_for_error())));
    }
    let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
    let args_array = args.get(2).cloned().unwrap_or(Value::Undefined);
    if let Value::Object(list_id) = args_array {
        // An array-like argument list: its elements are read through the property protocol.
        let (callee, this_value) = (target.clone(), this_arg);
        let step = super::array_generic::read_array_like(
            list_id,
            ctx.heap,
            Box::new(move |values, heap| {
                let list = match values {
                    Value::Array(id) => heap.array_elements(id).map(<[Value]>::to_vec).unwrap_or_default(),
                    _ => Vec::new(),
                };
                super::native_call::NativeStep::call_held(callee, this_value, list, Vec::new(), Box::new(|result, _| super::native_call::NativeStep::Done(result)))
            }),
        );
        return super::native_call::run(step, ctx.heap);
    }
    let apply_args = if matches!(args_array, Value::Null | Value::Undefined) {
        vec![]
    } else {
        match array_like_to_values(&args_array, ctx.heap) {
            Some(values) => values,
            None => return Err(type_error(ctx.heap, "Function.prototype.apply argumentsList must be an object")),
        }
    };
    Err(BuiltinError::Invoke {
        callee: target.clone(),
        this_arg,
        args: apply_args,
        new_object: None,
    })
}

pub fn function_to_string(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&target, ctx.heap) {
        return Err(type_error(ctx.heap, "Function.prototype.toString target must be callable"));
    }
    // Functions from source text show that text; the rest are native.
    let chunk = match &target {
        Value::Function(index) => ctx.program.and_then(|program| program.chunks.get(*index)),
        Value::DynamicFunction(index) => ctx.heap.dynamic_chunks.get(*index).map(|c| &**c),
        _ => None,
    };
    let shown = chunk.and_then(|chunk| chunk.source_span.as_ref()).filter(|source| !source.native);
    if let Some(text) = shown.and_then(|source| source.function_text()) {
        let anonymous = matches!(target, Value::DynamicFunction(index) if ctx.heap.constructed_functions.contains(&index));
        return Ok(Value::String(JsStr::from(match text.find('(') {
            Some(at) if anonymous => format!("{} anonymous{}", &text[..at], &text[at..]),
            _ => text.to_string(),
        })));
    }
    // A bound function's name ("bound f") is not an identifier: it prints anonymously.
    let bound = matches!(target, Value::BoundFunction(..) | Value::BoundBuiltin(..));
    let name = if bound { String::new() } else { callable_name(&target, ctx.heap) };
    let source = if name.is_empty() {
        "function () { [native code] }".to_string()
    } else {
        format!("function {}() {{ [native code] }}", name)
    };
    Ok(Value::String(JsStr::from(source)))
}

pub fn function_bind(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if args.is_empty() {
        return Err(type_error(ctx.heap, "Function.prototype.bind requires a callable this"));
    }
    let target = &args[0];
    if !is_callable_value(target, ctx.heap) {
        return Err(BuiltinError::Throw(super::error::type_error(
            &[Value::String(JsStr::from(format!("Function.prototype.bind target must be callable (got {})", target.type_name_for_error())))],
            ctx.heap,
        )));
    }
    let target = target.clone();
    let this = args.get(1).cloned().unwrap_or(Value::Undefined);
    let added: Vec<Value> = args.iter().skip(2).cloned().collect();
    // `name` and `length` are read with Get, so a script getter runs first.
    let rethrow: native_call::AbruptFn = Rc::new(|_, thrown| NativeStep::Throw(thrown));
    let length_rethrow = rethrow.clone();
    let step = native_call::get_step(
        target.clone(),
        "name",
        ctx.heap,
        Box::new(move |name, heap| {
            native_call::get_step(
                target.clone(),
                "length",
                heap,
                Box::new(move |length, heap| {
                    let bound = make_bound(heap, target, this, added, name, length);
                    NativeStep::Done(Value::BoundFunction(Rc::new(bound)))
                }),
                length_rethrow,
            )
        }),
        rethrow,
    );
    native_call::run(step, ctx.heap)
}

/// The bound function for `target` with `added` arguments, given the target's
/// `name` and `length` as read.
fn make_bound(heap: &mut Heap, target: Value, this: Value, added: Vec<Value>, name: Value, length: Value) -> BoundFunction {
    let name = match name {
        Value::String(name) => format!("bound {name}"),
        _ => "bound ".to_string(),
    };
    let length = match length {
        Value::Int(length) => Value::Int((length as i64 - added.len() as i64).max(0) as i32),
        Value::Number(length) if !length.is_nan() => Value::Number((length.trunc() - added.len() as f64).max(0.0)),
        _ => Value::Int(0),
    };
    let prototype = super::object::get_prototype_of(std::slice::from_ref(&target), heap);
    let prototype = heap.property_holder(&prototype);
    let object = heap.alloc_object_with_prototype(prototype);
    for (key, value) in [("length", length), ("name", Value::String(JsStr::from(name)))] {
        heap.set_prop(object, key, value);
        heap.set_own_property_attrs(object, key, crate::runtime::heap::property_map::attr::CONFIGURABLE);
    }
    // Binding a bound function adds arguments; `this` stays the first one bound.
    match target {
        Value::BoundFunction(inner) => BoundFunction {
            target: inner.target.clone(),
            this: inner.this.clone(),
            args: inner.args.iter().cloned().chain(added).collect(),
            object,
        },
        target => BoundFunction { target, this, args: added, object },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::builtins::{BuiltinContext, resolve};

    #[test]
    fn replaced_prototype_methods_are_used() {
        let source = r#"function main() {
            var bind = Function.prototype.bind, seen = 0;
            Function.prototype.bind = function () { seen++; return bind.apply(this, arguments); };
            String.prototype.trim = function () { return 'mine'; };
            Number.prototype.toFixed = function () { return 'fixed'; };
            Promise.prototype.then = function () { return 'then'; };
            (function () {}).bind(); Math.max.bind(null); [].slice.bind([]);
            return [seen, ' x '.trim(), (1).toFixed(2), Promise.resolve(1).then(), Math.max.name, Math.max.length].join(' ');
        }"#;
        assert_eq!(crate::driver::Driver::run_to_string(source).unwrap(), "3 mine fixed then max 2");
    }

    #[test]
    fn bound_functions_are_objects_of_their_own() {
        let source = r#"function main() {
            function f(a, b) { return [this && this.q, a, b].join(); }
            class K { constructor(a) { this.a = a; } static s() { return 's'; } }
            var b = f.bind({ q: 1 }, 2), twice = b.bind({ q: 9 }, 3), k = K.bind(null, 4);
            b.x = 5;
            var d = Object.getOwnPropertyDescriptor(b, 'name');
            return [b === [b][0], f.bind(null) === f.bind(null), b.x, Object.keys(b).join(), b.name, b.length, b(3), twice(), twice.name,
                b.constructor === Function, f.constructor === Function, Object.getPrototypeOf(b) === Function.prototype,
                d.value + d.writable + d.enumerable + d.configurable, 'x' in b, b.hasOwnProperty('length'), new Map([[b, 1]]).get(f.bind()),
                new k().a, new k() instanceof K, new k() instanceof k, typeof k.s, typeof JSON.stringify(b),
                [].slice.bind([1, 2, 3])(1).join('/'), Math.max.bind(null, 3)(1, 7), Function.prototype.call.bind([].join)([1, 2], '-')].join(' ');
        }"#;
        assert_eq!(
            crate::driver::Driver::run_to_string(source).unwrap(),
            "true false 5 x bound f 1 1,2,3 1,2,3 bound bound f true true true bound ffalsefalsetrue true true  4 true true undefined undefined 2/3 7 1-2"
        );
    }

    #[test]
    fn function_call_accepts_object_with_call_slot() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let object_id = ctx.heap.alloc_object();
        let string_ctor_id = resolve("Type", "String").expect("String constructor builtin");
        ctx.heap
            .set_prop(object_id, "__call__", Value::Builtin(string_ctor_id));

        let result = function_call(
            &[
                Value::Object(object_id),
                Value::Undefined,
                Value::String(JsStr::from("abc".to_string())),
            ],
            &mut ctx,
        );

        assert!(matches!(
            result,
            Err(BuiltinError::Invoke {
                callee: Value::Object(id),
                ..
            }) if id == object_id
        ));
    }

    #[test]
    fn function_call_rejects_object_without_call_slot() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let object_id = ctx.heap.alloc_object();

        let result = function_call(
            &[Value::Object(object_id), Value::Undefined, Value::Int(1)],
            &mut ctx,
        );

        assert!(matches!(
            result,
            Err(BuiltinError::Throw(Value::Object(_)))
        ));
    }

    #[test]
    fn bind_on_bound_function_keeps_original_this() {
        let result = crate::driver::Driver::run(
            "function main() { function add(a, b) { return this.base + a + b; } var first = add.bind({ base: 1 }, 2); var second = first.bind({ base: 100 }, 3); return second(); }",
        )
        .expect("run");
        assert_eq!(result, 6);
    }

    #[test]
    fn bind_accepts_missing_this_argument() {
        let join_id = resolve("Array", "join").expect("join");
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };

        let bound = function_bind(&[Value::Builtin(join_id)], &mut ctx).expect("bind");
        assert!(matches!(&bound, Value::BoundFunction(bound) if bound.target == Value::Builtin(join_id)));
    }

    #[test]
    fn bind_builtin_with_preset_args_applies_them() {
        let result = crate::driver::Driver::run(
            "function main() { var arr = [1,2,3]; var join = arr.join.bind(arr, '-'); return join() === '1-2-3'; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn bind_call_with_preset_args_invokes_bound_target() {
        let result = crate::driver::Driver::run(
            "function main() { function add(a, b) { return a + b; } var callAdd = Function.call.bind(add, null, 2); return callAdd(3); }",
        )
        .expect("run");
        assert_eq!(result, 5);
    }

    #[test]
    fn function_apply_rejects_non_object_arguments_list() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let join_id = resolve("Array", "join").expect("join");
        let result = function_apply(
            &[Value::Builtin(join_id), Value::Undefined, Value::Int(1)],
            &mut ctx,
        );
        assert!(matches!(
            result,
            Err(BuiltinError::Throw(Value::Object(_)))
        ));
    }

    #[test]
    fn function_to_string_reports_native_code_for_builtin() {
        let result = crate::driver::Driver::run(
            "function main() { return Function.prototype.toString.call(Array.prototype.join).indexOf('[native code]') >= 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn function_to_string_rejects_non_callable_target() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let result = function_to_string(&[Value::Int(1)], &mut ctx);
        assert!(matches!(
            result,
            Err(BuiltinError::Throw(Value::Object(_)))
        ));
    }

    #[test]
    fn function_prototype_is_callable_and_answers_has_instance() {
        let result = crate::driver::Driver::run(
            "function main() { let r = 0; if (Function.prototype() === undefined && typeof Function.prototype === 'function') r += 1; function F() {} if (Function.prototype[Symbol.hasInstance].call(F, new F())) r += 2; if (!Function.prototype[Symbol.hasInstance].call(F, 1)) r += 4; const g = new Function('a,b', 'c', 'return a'); if (g.length === 3) r += 8; try { new Function('/*', '*/){'); } catch (e) { if (e instanceof SyntaxError) r += 16; } try { Function.prototype.call.call(undefined); } catch (e) { if (e instanceof TypeError) r += 32; } return r; }",
        )
        .expect("run");
        assert_eq!(result, 63);
    }
}
