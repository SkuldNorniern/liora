//! What compiled code calls for work not worth having inline. None of these run script. One that
//! cannot do its work returns 0 having changed nothing, and the interpreter does it instead.

use super::super::ops::{
    add_values, div_values, gt_values, gte_values, is_nullish, is_truthy, loose_eq, lt_values, lte_values, mod_values,
    mul_values, strict_eq, sub_values,
};
use super::Context;
use crate::ir::bytecode::ConstEntry;
use crate::runtime::builtins;
use crate::vm::interpreter::make_closure;
use crate::runtime::{JsStr, Value};

/// Bits for the operands a helper takes over; it drops them when it succeeds.
pub(super) const OWNS_FIRST: i64 = 1;
pub(super) const OWNS_SECOND: i64 = 2;

/// Drops the operands `owned` names.
unsafe fn release(first: *mut Value, second: *mut Value, owned: i64) {
    unsafe {
        if owned & OWNS_FIRST != 0 {
            first.drop_in_place();
        }
        if owned & OWNS_SECOND != 0 {
            second.drop_in_place();
        }
    }
}

pub(super) unsafe extern "C" fn clone_value(from: *const Value, to: *mut Value) -> i64 {
    unsafe { to.write((*from).clone()) };
    1
}

pub(super) unsafe extern "C" fn drop_value(value: *mut Value) -> i64 {
    unsafe { value.drop_in_place() };
    1
}

pub(super) unsafe extern "C" fn truthy(value: *const Value) -> i64 {
    i64::from(is_truthy(unsafe { &*value }))
}

/// Has the code stop at its next loop turn or call when the heap passed its limit.
unsafe fn grew(context: *mut Context) {
    unsafe {
        if (*(*context).heap).over_limit() {
            (*context).fuel = 0;
        }
    }
}

fn primitive(value: &Value) -> bool {
    matches!(value, Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_))
}

/// `+ - * / %` (by opcode) of numbers, and of what turns into numbers or text without script.
pub(super) unsafe extern "C" fn arithmetic(op: i64, a: *mut Value, b: *mut Value, owned: i64, out: *mut Value) -> i64 {
    let (left, right) = unsafe { (&*a, &*b) };
    if !(primitive(left) && primitive(right)) {
        return 0;
    }
    let value = match op {
        0x10 => add_values(left, right),
        0x11 => sub_values(left, right),
        0x12 => mul_values(left, right),
        0x13 => div_values(left, right),
        _ => mod_values(left, right),
    };
    if op == 0x10 && crate::runtime::js_str::take_refusal().is_some() {
        return 0;
    }
    unsafe {
        release(a, b, owned);
        out.write(value);
    }
    1
}

/// A comparison (by opcode): 0 or 1, or 2 when it is the interpreter's.
pub(super) unsafe extern "C" fn compare(op: i64, a: *mut Value, b: *mut Value, owned: i64) -> i64 {
    let (left, right) = unsafe { (&*a, &*b) };
    let result = match op {
        0x17 => strict_eq(left, right),
        0x1c => !strict_eq(left, right),
        0x2a | 0x2b => {
            if !(is_nullish(left) || is_nullish(right) || (primitive(left) && primitive(right))) {
                return 2;
            }
            loose_eq(left, right) == (op == 0x2a)
        }
        _ if !(primitive(left) && primitive(right)) => return 2,
        _ => {
            let result = match op {
                0x14 => lt_values(left, right),
                0x19 => lte_values(left, right),
                0x1a => gt_values(left, right),
                _ => gte_values(left, right),
            };
            matches!(result, Value::Bool(true))
        }
    };
    unsafe { release(a, b, owned) };
    i64::from(result)
}

pub(super) unsafe extern "C" fn get_property(context: *mut Context, object: *mut Value, name: *const JsStr, owned: i64, out: *mut Value) -> i64 {
    unsafe {
        let Some(value) = (*(*context).heap).quick_read(&*object, &*name) else { return 0 };
        release(object, object, owned);
        out.write(value);
    }
    1
}

pub(super) unsafe extern "C" fn get_global(context: *mut Context, name: *const JsStr, defined: i64, out: *mut Value) -> i64 {
    unsafe {
        let heap = &*(*context).heap;
        match heap.quick_read(&Value::Object(heap.global_object()), &*name) {
            Some(Value::Undefined) if defined != 0 => 0,
            Some(value) => {
                out.write(value);
                1
            }
            None => 0,
        }
    }
}

pub(super) unsafe extern "C" fn set_property(context: *mut Context, object: *const Value, name: *const JsStr, value: *const Value) -> i64 {
    unsafe {
        let written = (*(*context).heap).quick_write(&*object, &*name, &*value);
        grew(context);
        i64::from(written)
    }
}

pub(super) unsafe extern "C" fn get_element(context: *mut Context, object: *mut Value, key: *mut Value, owned: i64, out: *mut Value) -> i64 {
    unsafe {
        let heap = &*(*context).heap;
        let value = match &*key {
            Value::String(name) => heap.cached_read(&*object, name),
            _ => heap.element(&*object, &*key),
        };
        let Some(value) = value else { return 0 };
        release(object, key, owned);
        out.write(value);
    }
    1
}

pub(super) unsafe extern "C" fn set_element(context: *mut Context, object: *mut Value, key: *mut Value, value: *const Value, owned: i64) -> i64 {
    unsafe {
        if !(*(*context).heap).replace_element(&*object, &*key, &*value) {
            return 0;
        }
        release(object, key, owned);
    }
    1
}

pub(super) unsafe extern "C" fn new_object(context: *mut Context, out: *mut Value) -> i64 {
    unsafe { out.write(Value::Object((*(*context).heap).alloc_object())) };
    unsafe { grew(context) };
    1
}

pub(super) unsafe extern "C" fn new_array(context: *mut Context, out: *mut Value) -> i64 {
    unsafe { out.write(Value::Array((*(*context).heap).alloc_array())) };
    unsafe { grew(context) };
    1
}

/// Adds a value to the end of an array literal; it takes over the value when `owned`.
pub(super) unsafe extern "C" fn append(context: *mut Context, array: *const Value, value: *const Value, owned: i64) -> i64 {
    unsafe {
        let Value::Array(array) = *array else { return 0 };
        let value = if owned != 0 { value.read() } else { (*value).clone() };
        (*(*context).heap).array_push(array, value);
        grew(context);
    }
    1
}

/// A closure of the function that constant `index` names; variables it shares with the running
/// function move from its locals to cells.
pub(super) unsafe extern "C" fn closure(context: *mut Context, index: i64, locals: *mut Value, out: *mut Value) -> i64 {
    unsafe {
        let (heap, program, chunk) = (&mut *(*context).heap, &*(*context).program, &*(*context).chunk);
        let callee = match chunk.constants.get(index as usize) {
            Some(ConstEntry::Function(function)) => program.chunks.shared(*function).cloned(),
            Some(ConstEntry::DynamicFunction(function)) => heap.dynamic_chunks.get(*function).cloned(),
            _ => None,
        };
        let Some(callee) = callee else { return 0 };
        let count = chunk.num_locals as usize;
        let locals = std::slice::from_raw_parts_mut(locals, count);
        out.write(make_closure(locals, heap, chunk, callee, 0, count));
        (*context).cells = heap.capture_cells.as_ptr();
        grew(context);
    }
    1
}

/// A call of a builtin that only computes: `at` holds the receiver, the function and the
/// arguments, and gets the result.
pub(super) unsafe extern "C" fn call_builtin(context: *mut Context, at: *mut Value, count: i64) -> i64 {
    unsafe {
        let count = count as usize;
        let heap = &mut *(*context).heap;
        let Value::Builtin(id) = *at.add(1) else { return 0 };
        if id == builtins::ARRAY_PUSH_BUILTIN_ID && count == 1 {
            let Value::Array(array) = *at else { return 0 };
            heap.array_push(array, at.add(2).read());
            grew(context);
            at.write(Value::Int(heap.array_len(array) as i32));
            return 1;
        }
        let arguments = std::slice::from_raw_parts(at.add(2), count);
        let result = match builtins::category(id) {
            "Math" if arguments.iter().all(|value| matches!(value, Value::Int(_) | Value::Number(_))) => {
                let program = (*context).program.as_ref();
                if heap.builtin_takes_receiver(id) {
                    return 0;
                }
                builtins::dispatch(id, arguments, &mut builtins::BuiltinContext { heap, program })
            }
            _ => return 0,
        };
        let Ok(result) = result else { return 0 };
        for index in 0..count + 2 {
            at.add(index).drop_in_place();
        }
        at.write(result);
    }
    1
}
