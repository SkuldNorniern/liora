//! What compiled code calls for work not worth having inline. None of these run script. One that
//! cannot do its work returns 0 having changed nothing, and the interpreter does it instead.

use super::super::ops::{
    add_values, div_values, gt_values, gte_values, is_nullish, is_truthy, loose_eq, lt_values, lte_values, mod_values,
    mul_values, strict_eq, sub_values,
};
use super::compile::Note;
use super::{Asked, Code, Context, Stop, Stopped, Wrong};
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::{GeneratorState, GeneratorStatus};
use crate::runtime::builtins;
use crate::vm::calls::call_builtin as call_in_place;
use crate::vm::interpreter::make_closure;
use crate::runtime::heap::objects::Form;
use crate::runtime::heap::layout::{CallSite, ElementSite, GlobalSite, NewSite, PrivateSite, SuperSite};
use crate::runtime::heap::shapes::{Site, WriteSite};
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

pub(super) unsafe extern "C" fn get_property(context: *mut Context, object: *mut Value, name: *const JsStr, owned: i64, out: *mut Value, site: *mut Site) -> i64 {
    unsafe {
        let Some(value) = (*(*context).heap).read_at(&*object, &*name, &mut *site) else { return 0 };
        release(object, object, owned);
        out.write(value);
    }
    1
}

/// [`get_property`] of `length`.
pub(super) unsafe extern "C" fn get_length(context: *mut Context, object: *mut Value, name: *const JsStr, owned: i64, out: *mut Value, site: *mut ElementSite) -> i64 {
    unsafe {
        let heap = &*(*context).heap;
        let Some(value) = heap.quick_read(&*object, &*name) else { return 0 };
        heap.note_length(&*object, &mut *site);
        release(object, object, owned);
        out.write(value);
    }
    1
}

/// Reads the private field `key` of an object: 0 when it is not a field the object has.
pub(super) unsafe extern "C" fn get_private(context: *mut Context, object: *const Value, key: *mut Value, owned: i64, out: *mut Value, site: *mut PrivateSite) -> i64 {
    unsafe {
        let Some(value) = (*(*context).heap).private_field(&*object, &*key, &mut *site) else { return 0 };
        let value = value.clone();
        release(key, key, owned);
        out.write(value);
    }
    1
}

pub(super) unsafe extern "C" fn set_private(context: *mut Context, object: *const Value, key: *mut Value, value: *const Value, owned: i64, site: *mut PrivateSite) -> i64 {
    unsafe {
        let Some(field) = (*(*context).heap).private_field(&*object, &*key, &mut *site) else { return 0 };
        *field = (*value).clone();
        if let Value::String(_) | Value::BigInt(_) = *value {
            (*(*context).heap).charge(crate::runtime::Heap::value_bytes(&*value));
            grew(context);
        }
        release(key, key, owned);
    }
    1
}

/// The builtins that [`get_private`] and [`set_private`] do the usual work of.
pub(super) fn private_access() -> [u32; 2] {
    static IDS: std::sync::OnceLock<[u32; 2]> = std::sync::OnceLock::new();
    *IDS.get_or_init(|| ["get", "set"].map(|name| builtins::resolve("Private", name).unwrap_or(u32::MAX)))
}

pub(super) unsafe extern "C" fn get_global(context: *mut Context, name: *const JsStr, defined: i64, out: *mut Value, site: *mut GlobalSite) -> i64 {
    unsafe {
        let heap = &*(*context).heap;
        match heap.global_at(&*name, &mut *site) {
            Some(Value::Undefined) if defined != 0 => 0,
            Some(value) => {
                out.write(value);
                1
            }
            None => 0,
        }
    }
}

pub(super) unsafe extern "C" fn global_target(context: *mut Context, name: *const JsStr, mode: i64, out: *mut Value) -> i64 {
    unsafe {
        match (*(*context).heap).global_target(&*name, mode as u8) {
            Ok(target) => {
                out.write(target);
                1
            }
            Err(_) => 0,
        }
    }
}

pub(super) unsafe extern "C" fn set_property(context: *mut Context, object: *const Value, name: *const JsStr, value: *const Value, site: *mut WriteSite) -> i64 {
    unsafe {
        let written = (*(*context).heap).write_at(&*object, &*name, &*value, &mut *site);
        grew(context);
        i64::from(written)
    }
}

/// Gives an object literal or a class field's object its next property.
pub(super) unsafe extern "C" fn define_property(context: *mut Context, object: *const Value, name: *const JsStr, value: *const Value, site: *mut WriteSite) -> i64 {
    unsafe {
        let written = (*(*context).heap).define_at(&*object, &*name, &*value, &mut *site);
        grew(context);
        i64::from(written)
    }
}

pub(super) unsafe extern "C" fn get_element(context: *mut Context, object: *mut Value, key: *mut Value, owned: i64, out: *mut Value, site: *mut ElementSite) -> i64 {
    unsafe {
        let heap = &*(*context).heap;
        let value = match &*key {
            Value::String(name) if !name.has_lone() => heap.read_computed(&*object, name).or_else(|| heap.cached_read(&*object, name)),
            _ => heap.element(&*object, &*key),
        };
        let Some(value) = value else { return 0 };
        heap.note_elements(&*object, false, &mut *site);
        release(object, key, owned);
        out.write(value);
    }
    1
}

pub(super) unsafe extern "C" fn set_element(context: *mut Context, object: *mut Value, key: *mut Value, value: *const Value, owned: i64, site: *mut ElementSite) -> i64 {
    unsafe {
        let heap = &mut *(*context).heap;
        if let Value::String(name) = &*key {
            if name.has_lone() || !heap.write_computed(&*object, name, &*value) {
                return 0;
            }
            grew(context);
        } else if heap.replace_element(&*object, &*key, &*value) {
            heap.note_elements(&*object, true, &mut *site);
        } else {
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

/// An array of the `count` values from `at` on, which it takes over; the array goes there.
pub(super) unsafe extern "C" fn array_of(context: *mut Context, at: *mut Value, count: i64, total: i64) -> i64 {
    unsafe {
        let count = count as usize;
        let mut elements = Vec::with_capacity(count.max(total as usize));
        std::ptr::copy_nonoverlapping(at, elements.as_mut_ptr(), count);
        elements.set_len(count);
        at.write(Value::Array((*(*context).heap).alloc_array_of(elements)));
        grew(context);
    }
    1
}

/// An object of the `count` values from `at` on, which it takes over; the object goes there.
pub(super) unsafe extern "C" fn object_of(context: *mut Context, at: *mut Value, count: i64, names: *const Value, form: *mut Form) -> i64 {
    unsafe {
        let names = std::slice::from_raw_parts(names, count as usize).iter().map(|name| match name {
            Value::String(name) => name,
            _ => unreachable!("a name"),
        });
        let object = (*(*context).heap).object_of(names, at, Some(&mut *form));
        at.write(Value::Object(object));
        grew(context);
    }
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
pub(super) unsafe extern "C" fn closure(context: *mut Context, chunk: *const BytecodeChunk, index: i64, locals: *mut Value, out: *mut Value) -> i64 {
    unsafe {
        let (heap, program, chunk) = (&mut *(*context).heap, &*(*context).program, &*chunk);
        let callee = match chunk.constants.get(index as usize) {
            Some(ConstEntry::Function(function)) => program.chunks.shared(*function).cloned(),
            Some(ConstEntry::DynamicFunction(function)) => heap.dynamic_chunks.get(*function).cloned(),
            Some(ConstEntry::Code(code)) => Some(std::rc::Rc::clone(code)),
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

/// The type's name, as `typeof` gives it.
pub(super) unsafe extern "C" fn type_of(context: *mut Context, value: *mut Value, owned: i64, out: *mut Value) -> i64 {
    unsafe {
        let name = super::super::ops::type_name(&*value, &*(*context).heap);
        release(value, value, owned);
        out.write(Value::String(crate::runtime::heap::shapes::name(name)));
    }
    1
}

/// Where `super.name` looks for a member of the class in `value`, which goes to `out`.
unsafe fn super_base_of(context: *mut Context, value: *mut Value, owned: i64, out: *mut Value, site: *mut SuperSite, is_static: bool) -> i64 {
    unsafe {
        let base = (*(*context).heap).super_base_at(&*value, is_static, &mut *site);
        release(value, value, owned);
        out.write(base);
        grew(context);
    }
    1
}

pub(super) unsafe extern "C" fn super_base_instance(context: *mut Context, value: *mut Value, owned: i64, out: *mut Value, site: *mut SuperSite) -> i64 {
    unsafe { super_base_of(context, value, owned, out, site, false) }
}

pub(super) unsafe extern "C" fn super_base_static(context: *mut Context, value: *mut Value, owned: i64, out: *mut Value, site: *mut SuperSite) -> i64 {
    unsafe { super_base_of(context, value, owned, out, site, true) }
}

/// Runs a generator that waits up to its next `yield` or its end, with its locals at `room`:
/// what a loop's step gives. `None` when it needs a frame; it waits where it got to then.
unsafe fn step_generator(context: *mut Context, id: usize, room: *mut Value) -> Option<(Value, bool)> {
    unsafe {
        let heap = (*context).heap;
        let generator: *mut GeneratorState = (*heap).get_generator_mut(id)?;
        let chunk: *const BytecodeChunk = &*(*generator).chunk;
        let code = (*chunk).native.code()?;
        let (locals, operands) = ((*generator).locals.len(), (*generator).operand_stack.len());
        let takes_value = (*generator).status == GeneratorStatus::Suspended && !(*generator).midway;
        let end = room as usize + (code.num_locals + code.max_depth) * size_of::<Value>();
        if (*context).levels == 0 && !(*context).within_generator
            || (*context).fuel <= 1
            || (*heap).has_realms()
            || end > (*context).end as usize
            || locals != code.num_locals
            || code.depth_at((*generator).pc) != Some(operands + usize::from(takes_value))
        {
            return None;
        }
        let above = room.add(locals);
        std::ptr::copy_nonoverlapping((*generator).locals.as_ptr(), room, locals);
        (*generator).locals.set_len(0);
        std::ptr::copy_nonoverlapping((*generator).operand_stack.as_ptr(), above, operands);
        (*generator).operand_stack.set_len(0);
        if takes_value {
            above.add(operands).write(Value::Undefined);
        }
        (*generator).midway = false;
        (*generator).status = GeneratorStatus::Running;
        let this_value = match &(*generator).this_value {
            Value::Undefined | Value::Null if !(*chunk).is_strict => Value::Object((*heap).global_object()),
            this => this.clone(),
        };
        let outer = ((*context).this, (*context).new_target, (*context).levels, (*context).within_generator);
        (*context).this = &this_value;
        (*context).new_target = &Value::Undefined;
        (*context).levels = 0;
        (*context).within_generator = true;
        (*context).fuel -= 1;
        let (stop, pc, depth) = code.run(&mut *context, room, (*generator).pc);
        ((*context).this, (*context).new_target, (*context).levels, (*context).within_generator) = outer;
        (*context).cells = (*heap).capture_cells.as_ptr();
        let generator: *mut GeneratorState = (*heap).get_generator_mut(id)?;
        if stop == Stop::Return {
            for place in 0..locals + depth {
                room.add(place).drop_in_place();
            }
            (*generator).status = GeneratorStatus::Completed;
            return Some((Value::Bool(true), false));
        }
        let yields = stop == Stop::Interpret && (*chunk).code[pc] == 0x60 && depth > 0;
        let left = depth - usize::from(yields);
        let yielded = yields.then(|| (above.add(left).read(), true));
        (*generator).locals.extend((0..locals).map(|place| room.add(place).read()));
        (*generator).operand_stack.extend((0..left).map(|place| above.add(place).read()));
        (*generator).pc = pc + usize::from(yields);
        (*generator).midway = !yields;
        (*generator).status = GeneratorStatus::Suspended;
        yielded
    }
}

/// The step needs a frame for the iterator's code: nothing was taken.
pub(super) const NEEDS_FRAME: i64 = 2;

/// Whether the iterator gave its next value, which goes to `out`.
pub(super) unsafe extern "C" fn step_iterator(context: *mut Context, iterator: *mut Value, owned: i64, out: *mut Value, room: *mut Value, site: *mut builtins::iterator::StepSite) -> i64 {
    unsafe {
        let (value, stepped) = match *iterator {
            Value::Generator(id) if builtins::generator::steps(id, &*(*context).heap) => match step_generator(context, id, room) {
                Some(step) => step,
                None => return NEEDS_FRAME,
            },
            _ => {
                let step = builtins::iterator::loop_step(&*iterator, &mut *(*context).heap);
                if step.1 {
                    builtins::iterator::note_step(&*iterator, &*(*context).heap, &mut *site);
                }
                step
            }
        };
        release(iterator, iterator, owned);
        out.write(value);
        grew(context);
        i64::from(stepped)
    }
}

/// Runs builtin `id` and puts its value at `out`. When it has none, that is left for the
/// interpreter and the result is 0.
unsafe fn run_builtin(context: *mut Context, id: u32, arguments: &mut [Value], out: &mut Option<Value>) -> i64 {
    unsafe {
        let mut wanted = builtins::BuiltinContext { heap: &mut *(*context).heap, program: (*context).program.as_ref() };
        let run = std::panic::AssertUnwindSafe(|| call_in_place(id, arguments, &mut wanted));
        let asked = match std::panic::catch_unwind(run) {
            Ok(Ok(value)) => {
                *out = Some(value);
                None
            }
            Ok(Err(error)) => Some(Asked::Error(error)),
            Err(panic) => Some(Asked::Panic(panic)),
        };
        (*context).cells = (*(*context).heap).capture_cells.as_ptr();
        grew(context);
        (*context).asked = asked;
        i64::from(out.is_some())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Quick {
    No,
    Floor,
    Ceil,
    Sqrt,
    Abs,
    Min,
    Max,
    CharCodeAt,
    MapGet,
    MapHas,
    SetHas,
}

/// Calls of these with plain arguments.
#[inline(always)]
unsafe fn quick_builtin(id: u32, this: &Value, arguments: &[Value], heap: &crate::runtime::Heap) -> Option<Value> {
    static KINDS: std::sync::LazyLock<Vec<Quick>> = std::sync::LazyLock::new(|| {
        let known = [
            ("Math", "floor", Quick::Floor),
            ("Math", "ceil", Quick::Ceil),
            ("Math", "sqrt", Quick::Sqrt),
            ("Math", "abs", Quick::Abs),
            ("Math", "min", Quick::Min),
            ("Math", "max", Quick::Max),
            ("String", "charCodeAt", Quick::CharCodeAt),
            ("Map", "get", Quick::MapGet),
            ("Map", "has", Quick::MapHas),
            ("Set", "has", Quick::SetHas),
        ];
        let mut kinds = Vec::new();
        for (category, name, kind) in known {
            let Some(id) = builtins::resolve(category, name) else { continue };
            let id = id as usize;
            kinds.resize(kinds.len().max(id + 1), Quick::No);
            kinds[id] = kind;
        }
        kinds
    });
    let kind = *KINDS.get(id as usize)?;
    let number = |at: usize| match arguments.get(at) {
        Some(Value::Int(value)) => Some(f64::from(*value)),
        Some(Value::Number(value)) => Some(*value),
        _ => None,
    };
    let rounded = |round: fn(f64) -> f64| match arguments.first()? {
        Value::Int(value) => Some(Value::Int(*value)),
        Value::Number(value) => Some(builtins::number_to_value(round(*value))),
        _ => None,
    };
    match kind {
        Quick::No => None,
        Quick::Floor => rounded(f64::floor),
        Quick::Ceil => rounded(f64::ceil),
        Quick::Sqrt => Some(builtins::number_to_value(number(0)?.sqrt())),
        Quick::Abs => Some(builtins::number_to_value(number(0)?.abs())),
        Quick::Min if arguments.len() == 2 => Some(builtins::number_to_value(builtins::math::js_min2(number(0)?, number(1)?))),
        Quick::Max if arguments.len() == 2 => Some(builtins::number_to_value(builtins::math::js_max2(number(0)?, number(1)?))),
        Quick::CharCodeAt => match (this, arguments) {
            (Value::String(text), [Value::Int(at)]) => text.unit_at(usize::try_from(*at).ok()?).map(|unit| Value::Int(unit.into())),
            _ => None,
        },
        Quick::MapGet | Quick::MapHas => match (this, arguments.first()) {
            (Value::Map(map), Some(key)) if !heap.map_table(*map)?.weak => Some(match kind {
                Quick::MapGet => heap.map_get(*map, key),
                _ => Value::Bool(heap.map_has(*map, key)),
            }),
            _ => None,
        },
        Quick::SetHas => match (this, arguments.first()) {
            (Value::Set(set), Some(value)) if !heap.set_table(*set)?.weak => Some(Value::Bool(heap.set_has(*set, value))),
            _ => None,
        },
        _ => None,
    }
}

/// Builtins that look at the frames above them are the interpreter's.
fn stands_alone(id: u32) -> bool {
    builtins::traits(id) & (builtins::ERROR | builtins::READS_SCOPE) == 0
}

/// A call of a builtin as a value: `at` holds the receiver, the function and the arguments, and
/// gets the result.
pub(super) unsafe extern "C" fn call_builtin(context: *mut Context, at: *mut Value, count: i64) -> i64 {
    unsafe {
        let count = count as usize;
        let heap = &mut *(*context).heap;
        let Value::Builtin(mut id) = *at.add(1) else { return 0 };
        if (*context).within_generator {
            return 0;
        }
        if id == builtins::ARRAY_PUSH_BUILTIN_ID && count == 1 {
            let Value::Array(array) = *at else { return 0 };
            if heap.array_restricted(array) {
                return 0;
            }
            heap.array_push(array, at.add(2).read());
            grew(context);
            at.write(Value::Int(heap.array_len(array) as i32));
            return 1;
        }
        if let Some(value) = quick_builtin(id, &*at, std::slice::from_raw_parts(at.add(2), count), heap) {
            std::ptr::drop_in_place(std::slice::from_raw_parts_mut(at, count + 2));
            at.write(value);
            return 1;
        }
        // `slice.call(list, 1)`: the function is where a receiver goes, and the receiver the first argument.
        let mut first = 1;
        if builtins::traits(id) & builtins::FUNCTION_CALL != 0 {
            match *at {
                Value::Builtin(called) if count > 0 => id = called,
                _ => return 0,
            }
            first = 2;
        }
        if !stands_alone(id) {
            return 0;
        }
        let operands = std::slice::from_raw_parts_mut(at, count + 2);
        let mut out = None;
        let takes_receiver = heap.builtin_takes_receiver(id);
        if first == 1 {
            operands.swap(0, 1);
        }
        let done = run_builtin(context, id, &mut operands[if takes_receiver { first } else { first + 1 }..], &mut out);
        if first == 1 {
            operands.swap(0, 1);
        }
        if let Some(value) = out {
            std::ptr::drop_in_place(operands);
            at.write(value);
        }
        done
    }
}

/// A call the compiler made of a builtin: `at` holds its arguments and gets the result.
pub(super) unsafe extern "C" fn call_known(context: *mut Context, at: *mut Value, id: i64, count: i64) -> i64 {
    unsafe {
        if (*context).within_generator {
            return 0;
        }
        let (id, heap) = (id as u32, &*(*context).heap);
        let operands = std::slice::from_raw_parts_mut(at, count as usize);
        if let Some(receiver) = operands.first()
            && is_nullish(receiver)
            && heap.builtin_is_method(id)
        {
            return 0;
        }
        let mut out = None;
        let done = run_builtin(context, id | heap.realm_tag(), operands, &mut out);
        if let Some(value) = out {
            std::ptr::drop_in_place(operands);
            at.write(value);
        }
        done
    }
}

/// Whether [`call_known`] runs builtin `id`.
pub(super) fn known_runs(id: u32) -> bool {
    stands_alone(id)
}

/// What a call of a script function came to: nothing was changed, the value is in place, or the
/// function stopped and [`Context::stopped`] has it.
const REFUSED: i64 = 0;
pub(super) const CALLED: i64 = 1;
pub(super) const STOPPED: i64 = 2;

/// The code of a script function, when it can be entered from here.
#[inline(always)]
unsafe fn code_of<'a>(context: *mut Context, callee: &Value, room: *mut Value) -> Option<(&'a BytecodeChunk, &'a Code)> {
    unsafe {
        let chunk: &BytecodeChunk = match *callee {
            Value::DynamicFunction(function) => (&(*(*context).heap).dynamic_chunks).get(function)?,
            Value::Function(function) => (*(*context).program).chunks.get(function)?,
            _ => return None,
        };
        let code = chunk.native.code()?;
        let needed = (code.num_locals + code.max_depth) * size_of::<Value>();
        let fits = (room as usize) + needed <= (*context).end as usize;
        ((*context).levels > 0 && (*context).fuel > 1 && fits).then_some((chunk, code))
    }
}

/// `at` holds `this`, the function and the arguments, and gets the result.
pub(super) unsafe extern "C" fn call_script(context: *mut Context, at: *mut Value, count: i64, site: *mut CallSite) -> i64 {
    unsafe {
        let Some((chunk, code)) = code_of(context, &*at.add(1), at) else { return REFUSED };
        if !code.plain_call {
            return REFUSED;
        }
        let mut count = count as usize;
        if code.direct {
            if count <= code.params
                && let Some(site) = site.as_mut()
            {
                note_call(context, &*at.add(1), code, site);
            }
            for extra in code.params..count {
                let_go(at.add(2 + extra));
            }
            count = count.min(code.params);
            match code.enter(context, at, count) {
                super::RETURNED => return CALLED,
                super::UNENTERED => {}
                out => return note_stop(context, at, out),
            }
        }
        let (mut this_value, callee) = (take(at), take(at.add(1)));
        if !chunk.is_strict && matches!(this_value, Value::Undefined | Value::Null) {
            this_value = Value::Object((*(*context).heap).global_object());
        }
        enter(context, chunk, code, callee, this_value, None, at, at.add(2), count)
    }
}

/// Has the site enter `callee` itself from now on.
unsafe fn note_call(context: *mut Context, callee: &Value, code: &Code, site: &mut CallSite) {
    unsafe {
        match *callee {
            Value::DynamicFunction(function) => {
                let chunk = &(&(*(*context).heap).dynamic_chunks)[function];
                site.known = std::rc::Rc::downgrade(chunk);
                site.chunk = std::mem::transmute_copy::<std::rc::Rc<BytecodeChunk>, usize>(chunk);
                site.function = usize::MAX;
            }
            Value::Function(function) => {
                (site.chunk, site.function, site.program) = (0, function, (*context).program as usize);
            }
            _ => return,
        }
        site.door = code.door.as_ptr() as usize;
    }
}

/// Keeps a directly entered call that stopped, for a frame: its values go down to where the
/// operands of the call began, and so do those of the calls in it.
pub(super) unsafe extern "C" fn note_stop(context: *mut Context, at: *mut Value, out: i64) -> i64 {
    unsafe {
        let (stop, pc, depth) = super::stopped_at(out);
        let (mut this_value, callee) = (take(at), take(at.add(1)));
        let chunk: *const BytecodeChunk = match callee {
            Value::DynamicFunction(function) => &*(&(*(*context).heap).dynamic_chunks)[function],
            Value::Function(function) => (*(*context).program).chunks.get(function).expect("the function ran"),
            _ => unreachable!("the function ran"),
        };
        if !(*chunk).is_strict && is_nullish(&this_value) {
            this_value = Value::Object((*(*context).heap).global_object());
        }
        let calls = &mut (*context).stopped;
        let end = match calls.first() {
            Some(call) => call.locals.add((*call.chunk).num_locals as usize + call.depth),
            None => at.add(2 + (*chunk).num_locals as usize + depth),
        };
        std::ptr::copy(at.add(2), at, end.offset_from(at) as usize - 2);
        for call in &mut *calls {
            call.locals = call.locals.sub(2);
        }
        calls.push(Stopped { callee, chunk, this_value, new_object: None, locals: at, stop, pc, depth });
        STOPPED
    }
}

/// What sloppy code reads as its `this`, in place of nothing.
pub(super) unsafe extern "C" fn global_this(context: *mut Context, place: *mut Value) -> i64 {
    unsafe { place.write(Value::Object((*(*context).heap).global_object())) };
    1
}

pub(super) unsafe extern "C" fn note_wrong(wrong: *const Wrong, kind: i64, at: i64) -> i64 {
    let at = at as usize;
    unsafe {
        (*wrong).note(match kind {
            0 => Note::Local(at),
            1 => Note::Int,
            _ => Note::Number(at),
        });
    }
    1
}

/// Drops `count` values.
pub(super) unsafe extern "C" fn drop_all(first: *mut Value, count: i64) -> i64 {
    for at in 0..count as usize {
        unsafe { let_go(first.add(at)) };
    }
    1
}

/// `new`: `at` holds the function and the arguments, and gets the object.
pub(super) unsafe extern "C" fn construct_script(context: *mut Context, at: *mut Value, count: i64, site: *mut NewSite) -> i64 {
    unsafe {
        let Some((chunk, code)) = code_of(context, &*at, at) else { return REFUSED };
        if !code.plain_construct {
            return REFUSED;
        }
        let heap = &mut *(*context).heap;
        let prototype = match *at {
            Value::DynamicFunction(function) => heap.prototype_at(function, &mut *site),
            Value::Function(function) => heap.ensure_function_prototype(function),
            _ => return REFUSED,
        };
        let object = heap.alloc_object_with_prototype(Some(prototype));
        grew(context);
        let mut count = count as usize;
        if code.direct {
            for extra in code.params..count {
                let_go(at.add(1 + extra));
            }
            count = count.min(code.params);
            // Room for `this` below the function.
            for place in (0..=count).rev() {
                move_value(at.add(place), at.add(place + 1));
            }
            at.write(Value::Object(object));
            (*context).constructs = i64::from(code.reads_target);
            let out = code.enter(context, at, count);
            (*context).constructs = 0;
            match out {
                super::RETURNED => {
                    if (*at).is_primitive() {
                        let_go(at);
                        at.write(Value::Object(object));
                    }
                    return CALLED;
                }
                super::UNENTERED => {
                    for place in 0..=count {
                        move_value(at.add(place + 1), at.add(place));
                    }
                }
                out => {
                    let stopped = note_stop(context, at, out);
                    if let Some(call) = (*context).stopped.last_mut() {
                        call.new_object = Some(object);
                    }
                    return stopped;
                }
            }
        }
        enter(context, chunk, code, at.read(), Value::Object(object), Some(object), at, at.add(1), count)
    }
}

/// Moves a value by halves, as compiled code writes them: the processor has to wait for both to
/// reach memory when they are read as one.
#[inline(always)]
unsafe fn move_value(from: *const Value, to: *mut Value) {
    type Half = std::mem::MaybeUninit<u64>;
    const _: () = assert!(size_of::<Value>() == 2 * size_of::<Half>());
    let (from, to) = (from.cast::<Half>(), to.cast::<Half>());
    unsafe {
        let (first, second) = (from.read_volatile(), from.add(1).read_volatile());
        to.write_volatile(first);
        to.add(1).write_volatile(second);
    }
}

#[inline(always)]
unsafe fn take(from: *const Value) -> Value {
    let mut value = std::mem::MaybeUninit::uninit();
    unsafe {
        move_value(from, value.as_mut_ptr());
        value.assume_init()
    }
}

/// Drops the value at `place`, without a call when it is a plain one.
#[inline(always)]
unsafe fn let_go(place: *mut Value) {
    unsafe {
        if i64::from(place.cast::<u8>().read()) >= super::compile::tag::STRING {
            place.drop_in_place();
        }
    }
}

/// Runs a function's code on locals that begin at `locals`, with `count` arguments from `first` on.
#[inline(always)]
unsafe fn enter(
    context: *mut Context,
    chunk: &BytecodeChunk,
    code: &Code,
    callee: Value,
    this_value: Value,
    new_object: Option<usize>,
    locals: *mut Value,
    first: *mut Value,
    count: usize,
) -> i64 {
    unsafe {
        let taken = count.min(code.params);
        for extra in taken..count {
            let_go(first.add(extra));
        }
        for slot in 0..taken {
            move_value(first.add(slot), locals.add(slot));
        }
        for slot in taken..code.num_locals {
            locals.add(slot).write(Value::Undefined);
        }
        if code.captures
            && let Value::DynamicFunction(function) = callee
        {
            for (slot, cell) in (*(*context).heap).captures(function) {
                if slot < code.num_locals {
                    let local = locals.add(slot);
                    let_go(local);
                    local.write(Value::Cell(cell));
                }
            }
        }
        let (outer_this, outer_target) = ((*context).this, (*context).new_target);
        let (mut callee, mut this_value) = (std::mem::ManuallyDrop::new(callee), std::mem::ManuallyDrop::new(this_value));
        (*context).this = &*this_value;
        (*context).new_target = if new_object.is_some() { &*callee } else { &Value::Undefined };
        (*context).levels -= 1;
        (*context).fuel -= 1;
        let (stop, pc, depth) = code.run(&mut *context, locals, 0);
        (*context).levels += 1;
        (*context).this = outer_this;
        (*context).new_target = outer_target;
        if stop != Stop::Return {
            let (callee, this_value) = (std::mem::ManuallyDrop::into_inner(callee), std::mem::ManuallyDrop::into_inner(this_value));
            (*context).stopped.push(Stopped { callee, chunk, this_value, new_object, locals, stop, pc, depth });
            return STOPPED;
        }
        let operands = locals.add(code.num_locals);
        let value = if depth > 0 { take(operands.add(depth - 1)) } else { Value::Undefined };
        for place in 0..code.num_locals + depth.saturating_sub(1) {
            let_go(locals.add(place));
        }
        let_go(&mut *callee);
        let_go(&mut *this_value);
        locals.write(match new_object {
            Some(object) if value.is_primitive() => Value::Object(object),
            _ => value,
        });
        CALLED
    }
}
