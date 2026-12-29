//! What a mutating `Array.prototype` method meets on an array whose elements,
//! `length` or extensibility are restricted: the first write or delete the
//! method would make that is refused throws a TypeError, before the array changes.
use super::{BUILTINS, BuiltinContext, BuiltinError, error, to_number};
use crate::runtime::heap::property_map::attr;
use crate::runtime::{Heap, JsStr, Value};

struct Restricted<'a> {
    heap: &'a Heap,
    id: usize,
    length: usize,
}

impl Restricted<'_> {
    fn present(&self, index: usize) -> bool {
        index < self.length && !self.heap.array_is_hole(self.id, index)
    }

    fn flags(&self, index: usize) -> u8 {
        self.heap.array_element_attrs(self.id, index).unwrap_or(attr::DEFAULT)
    }

    fn can_set(&self, index: usize) -> bool {
        if self.heap.array_accessor(self.id, index).is_some() {
            return true;
        }
        if self.present(index) { self.flags(index) & attr::WRITABLE != 0 } else { self.heap.array_extensible(self.id) }
    }

    fn can_delete(&self, index: usize) -> bool {
        !self.present(index) || self.flags(index) & attr::CONFIGURABLE != 0
    }

    fn can_set_length(&self) -> bool {
        self.heap.array_length_writable(self.id)
    }

    fn move_to(&self, from: usize, to: usize) -> bool {
        if self.present(from) { self.can_set(to) } else { self.can_delete(to) }
    }
}

fn relative(value: Option<&Value>, length: usize, default: usize) -> Option<usize> {
    let Some(value) = value else { return Some(default) };
    if matches!(value, Value::Object(_) | Value::Array(_) | Value::Function(_) | Value::Symbol(_) | Value::BigInt(_)) {
        return None;
    }
    if matches!(value, Value::Undefined) {
        return Some(default);
    }
    let number = to_number(value);
    let number = if number.is_nan() { 0.0 } else { number.trunc() };
    let length = length as f64;
    Some(if number < 0.0 { (length + number).max(0.0) } else { number.min(length) } as usize)
}

fn count(value: Option<&Value>, most: usize) -> Option<usize> {
    let value = value?;
    if matches!(value, Value::Object(_) | Value::Array(_) | Value::Function(_) | Value::Symbol(_) | Value::BigInt(_)) {
        return None;
    }
    let number = to_number(value);
    Some(if number.is_nan() { 0.0 } else { number.trunc().clamp(0.0, most as f64) } as usize)
}

fn allows(method: &str, args: &[Value], state: &Restricted) -> bool {
    let length = state.length;
    let items = args.len().saturating_sub(1);
    match method {
        "push" => state.can_set_length() && (0..items).all(|offset| state.can_set(length + offset)),
        "pop" => state.can_set_length() && (length == 0 || state.can_delete(length - 1)),
        "shift" => {
            state.can_set_length() && (length == 0 || ((1..length).all(|from| state.move_to(from, from - 1)) && state.can_delete(length - 1)))
        }
        "unshift" => {
            state.can_set_length() && (items == 0 || ((1..=length).rev().all(|from| state.move_to(from - 1, from - 1 + items)) && (0..items).all(|at| state.can_set(at))))
        }
        "reverse" => (0..length / 2).all(|lower| {
            let upper = length - 1 - lower;
            match (state.present(lower), state.present(upper)) {
                (true, true) => state.can_set(lower) && state.can_set(upper),
                (true, false) => state.can_set(upper) && state.can_delete(lower),
                (false, true) => state.can_set(lower) && state.can_delete(upper),
                (false, false) => true,
            }
        }),
        "sort" => {
            let present = (0..length).filter(|index| state.present(*index)).count();
            (0..present).all(|index| state.can_set(index)) && (present..length).all(|index| state.can_delete(index))
        }
        "fill" => {
            let (Some(start), Some(end)) = (relative(args.get(2), length, 0), relative(args.get(3), length, length)) else { return true };
            (start..end).all(|index| state.can_set(index))
        }
        "copyWithin" => {
            let (Some(to), Some(from), Some(end)) = (relative(args.get(1), length, 0), relative(args.get(2), length, 0), relative(args.get(3), length, length)) else { return true };
            let count = end.saturating_sub(from).min(length - to);
            let backwards = from < to && to < from + count;
            let moves: Vec<usize> = if backwards { (0..count).rev().collect() } else { (0..count).collect() };
            moves.into_iter().all(|offset| state.move_to(from + offset, to + offset))
        }
        "splice" => {
            let Some(start) = relative(args.get(1), length, 0) else { return true };
            let deleted = match args.len() {
                0 | 1 => 0,
                2 => length - start,
                _ => match count(args.get(2), length - start) {
                    Some(count) => count,
                    None => return true,
                },
            };
            let added = args.len().saturating_sub(3);
            let moved = if added < deleted {
                (start..length - deleted).all(|at| state.move_to(at + deleted, at + added))
                    && (length - deleted + added..length).all(|at| state.can_delete(at))
            } else {
                (start..length - deleted).rev().all(|at| state.move_to(at + deleted, at + added))
            };
            moved && (0..added).all(|at| state.can_set(start + at)) && state.can_set_length()
        }
        _ => true,
    }
}

/// An error for a mutating method that a restricted array receiver refuses.
pub(super) fn refusal(index: usize, args: &[Value], ctx: &mut BuiltinContext) -> Option<BuiltinError> {
    let Some(Value::Array(id)) = args.first() else { return None };
    let heap: &mut Heap = ctx.heap;
    if heap.array_attrs_is_empty() || BUILTINS[index].category != "Array" || !heap.array_restricted(*id) {
        return None;
    }
    let method = BUILTINS[index].name;
    if !matches!(method, "push" | "pop" | "shift" | "unshift" | "reverse" | "sort" | "fill" | "copyWithin" | "splice") {
        return None;
    }
    let state = Restricted { heap, id: *id, length: heap.array_len(*id) };
    if allows(method, args, &state) {
        return None;
    }
    let message = format!("Cannot modify a restricted array in Array.prototype.{method}");
    Some(BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message))], ctx.heap)))
}
