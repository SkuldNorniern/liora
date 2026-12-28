//! The instructions that touch only the operand stack and the running frame's
//! locals, and property access the caches answer, run in one tight loop.
//! Anything else, or an operand that may run script or fail, is left for the
//! interpreter's main loop.

use super::ops::{
    add_values, gt_values, gte_values, int_add, int_mul, int_rem, int_sub, is_nullish, is_truthy, loose_eq, lt_values,
    lte_values, mul_values, strict_eq, sub_values,
};
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::{Heap, Value};

fn numeric(value: &Value) -> bool {
    matches!(value, Value::Int(_) | Value::Number(_))
}

/// Runs at most `budget` instructions from `pc`. `assigns` is false when the
/// next store defines a property instead of assigning it. Returns where it stopped and
/// how many it ran; the instruction there has not started.
pub(super) fn run(
    stack: &mut Vec<Value>,
    heap: &mut Heap,
    chunk: &BytecodeChunk,
    this: &Value,
    assigns: bool,
    stack_base: usize,
    num_locals: usize,
    mut pc: usize,
    budget: u32,
) -> (usize, u32) {
    let code = &*chunk.code;
    // A store to a parameter the arguments object mirrors goes through the main loop.
    let plain_store = chunk.arguments_slot.is_none() || chunk.mapped_arguments_slots.is_empty();
    let floor = stack_base + num_locals;
    if stack.len() < floor {
        return (pc, 0);
    }
    let byte = |at: usize| code.get(at).copied();
    let short = |at: usize| Some(u16::from_le_bytes([*code.get(at)?, *code.get(at + 1)?]));
    let word = |at: usize| Some(i32::from_le_bytes(code.get(at..at + 4)?.try_into().ok()?));
    let target = |from: usize, offset: i32| from.checked_add_signed(offset as isize).filter(|to| *to <= code.len());
    // The top two operands, when both are the frame's own.
    macro_rules! pair {
        () => {
            match stack.as_slice() {
                [below @ .., left, right] if below.len() >= floor => (left, right),
                _ => break,
            }
        };
    }
    // Replaces the top two operands with a value.
    macro_rules! binary {
        ($value:expr) => {{
            let value = $value;
            stack.pop();
            if let Some(top) = stack.last_mut() {
                *top = value;
            }
            pc += 1;
        }};
    }
    macro_rules! arithmetic {
        ($int:path, $any:path) => {{
            let value = match pair!() {
                (Value::Int(a), Value::Int(b)) => $int(*a, *b),
                (a, b) if numeric(a) && numeric(b) => $any(a, b),
                _ => break,
            };
            binary!(value)
        }};
    }
    macro_rules! compare {
        ($op:tt, $any:path) => {{
            let value = match pair!() {
                (Value::Int(a), Value::Int(b)) => Value::Bool(a $op b),
                (a, b) if numeric(a) && numeric(b) => $any(a, b),
                _ => break,
            };
            binary!(value)
        }};
    }
    macro_rules! bits {
        ($op:tt) => {{
            let value = match pair!() {
                (Value::Int(a), Value::Int(b)) => Value::Int(a $op b),
                _ => break,
            };
            binary!(value)
        }};
    }
    // The string constant named by the 1, 2 or 4 byte operand at `pc + 1`.
    macro_rules! name {
        ($size:expr) => {{
            let index = match $size {
                1 => byte(pc + 1).map(usize::from),
                2 => short(pc + 1).map(usize::from),
                _ => word(pc + 1).map(|index| index as u32 as usize),
            };
            match index.and_then(|index| chunk.constants.get(index)) {
                Some(ConstEntry::String(name)) => name,
                _ => break,
            }
        }};
    }
    // Compiled code goes on where it can.
    let native = chunk.native.code().is_some();
    let mut left = budget;
    while left > 0 {
        let Some(op) = byte(pc) else { break };
        match op {
            // PushConst, PushConst16
            0x01 | 0x0f => {
                let (index, size) = if op == 0x01 {
                    let Some(index) = byte(pc + 1) else { break };
                    (index as usize, 2)
                } else {
                    let Some(index) = short(pc + 1) else { break };
                    (index as usize, 3)
                };
                let value = match chunk.constants.get(index) {
                    Some(ConstEntry::Int(n)) if i32::try_from(*n).is_ok() => Value::Int(*n as i32),
                    Some(ConstEntry::String(text)) => Value::String(text.clone()),
                    Some(ConstEntry::Bool(b)) => Value::Bool(*b),
                    Some(ConstEntry::Undefined) => Value::Undefined,
                    Some(ConstEntry::Uninit) => Value::Uninit,
                    Some(ConstEntry::Null) => Value::Null,
                    Some(ConstEntry::Float(n)) => Value::Number(*n),
                    Some(ConstEntry::Global(name)) => match heap.quick_read(&Value::Object(heap.global_object()), name) {
                        Some(value) => value,
                        None => break,
                    },
                    _ => break,
                };
                stack.push(value);
                pc += size;
            }
            // Pop
            0x02 => {
                if stack.len() <= floor {
                    break;
                }
                stack.pop();
                pc += 1;
            }
            // LoadLocal, LoadLocal16
            0x03 | 0x08 => {
                let (slot, size) = if op == 0x03 {
                    let Some(slot) = byte(pc + 1) else { break };
                    (slot as usize, 2)
                } else {
                    let Some(slot) = short(pc + 1) else { break };
                    (slot as usize, 3)
                };
                if slot >= num_locals {
                    break;
                }
                let value = heap.local(&stack[stack_base + slot]).clone();
                stack.push(value);
                pc += size;
            }
            // StoreLocal, StoreLocal16
            0x04 | 0x09 => {
                let (slot, size) = if op == 0x04 {
                    let Some(slot) = byte(pc + 1) else { break };
                    (slot as usize, 2)
                } else {
                    let Some(slot) = short(pc + 1) else { break };
                    (slot as usize, 3)
                };
                if !plain_store || slot >= num_locals || stack.len() <= floor {
                    break;
                }
                if let Some(value) = stack.pop() {
                    heap.assign_local(&mut stack[stack_base + slot], value);
                }
                pc += size;
            }
            // LoadThis: a primitive or missing `this` may need wrapping.
            0x05 => {
                if matches!(this, Value::Undefined | Value::Null | Value::String(_) | Value::Number(_) | Value::Int(_) | Value::Bool(_) | Value::Symbol(_) | Value::BigInt(_)) {
                    break;
                }
                stack.push(this.clone());
                pc += 1;
            }
            // Dup
            0x06 => {
                if stack.len() <= floor {
                    break;
                }
                let top = stack[stack.len() - 1].clone();
                stack.push(top);
                pc += 1;
            }
            // Swap
            0x07 => {
                let len = stack.len();
                if len < floor + 2 {
                    break;
                }
                stack.swap(len - 1, len - 2);
                pc += 1;
            }
            0x70 => {
                if stack.len() <= floor || matches!(stack.last(), Some(Value::Uninit)) {
                    break;
                }
                pc += 1;
            }
            0x10 => arithmetic!(int_add, add_values),
            0x11 => arithmetic!(int_sub, sub_values),
            0x12 => arithmetic!(int_mul, mul_values),
            // Mod
            0x15 => {
                let value = match pair!() {
                    (Value::Int(a), Value::Int(b)) => int_rem(*a, *b),
                    _ => break,
                };
                binary!(value)
            }
            0x14 => compare!(<, lt_values),
            0x19 => compare!(<=, lte_values),
            0x1a => compare!(>, gt_values),
            0x1b => compare!(>=, gte_values),
            // StrictEq, StrictNotEq
            0x17 | 0x1c => {
                let (a, b) = pair!();
                let equal = strict_eq(a, b);
                binary!(Value::Bool(equal == (op == 0x17)))
            }
            // Eq, NotEq: only against null or undefined, or between numbers.
            0x2a | 0x2b => {
                let (a, b) = pair!();
                if !(is_nullish(a) || is_nullish(b) || (numeric(a) && numeric(b))) {
                    break;
                }
                let equal = loose_eq(a, b);
                binary!(Value::Bool(equal == (op == 0x2a)))
            }
            0x24 => bits!(&),
            0x25 => bits!(|),
            0x26 => bits!(^),
            // Not
            0x18 => {
                if stack.len() <= floor {
                    break;
                }
                if let Some(top) = stack.last_mut() {
                    *top = Value::Bool(!is_truthy(top));
                }
                pc += 1;
            }
            // JumpIfFalse, JumpIfNullish and Jump, with 16-bit and 32-bit offsets
            0x30..=0x32 | 0x64..=0x66 => {
                let (offset, from) = if op < 0x40 {
                    let Some(offset) = short(pc + 1) else { break };
                    (i32::from(offset as i16), pc + 3)
                } else {
                    let Some(offset) = word(pc + 1) else { break };
                    (offset, pc + 5)
                };
                let Some(to) = target(from, offset) else { break };
                let taken = if matches!(op, 0x31 | 0x65) {
                    true
                } else {
                    if stack.len() <= floor {
                        break;
                    }
                    let Some(value) = stack.pop() else { break };
                    if matches!(op, 0x30 | 0x64) { !is_truthy(&value) } else { is_nullish(&value) }
                };
                if taken && to <= pc {
                    chunk.native.warm();
                    if chunk.native.is_due() {
                        pc = to;
                        left -= 1;
                        break;
                    }
                }
                pc = if taken { to } else { from };
            }
            // CheckGlobal and the read that follows it
            0x4a..=0x4c => {
                let size = 1 << (op - 0x4a);
                let name = name!(size);
                let read = match byte(pc + 1 + size) {
                    Some(0x52) => 2,
                    Some(0x57) => 3,
                    _ => 5,
                };
                match heap.quick_read(&Value::Object(heap.global_object()), name) {
                    Some(value) if !matches!(value, Value::Undefined) => stack.push(value),
                    _ => break,
                }
                pc += 1 + size + read;
            }
            // GetProp
            0x52 | 0x57 | 0x48 => {
                let size = match op {
                    0x52 => 1,
                    0x57 => 2,
                    _ => 4,
                };
                let name = name!(size);
                if stack.len() <= floor {
                    break;
                }
                let Some(top) = stack.last_mut() else { break };
                let Some(value) = heap.quick_read(top, name) else { break };
                *top = value;
                pc += 1 + size;
            }
            // SetProp: the value stays on the stack.
            0x53 | 0x58 | 0x49 => {
                let size = match op {
                    0x53 => 1,
                    0x58 => 2,
                    _ => 4,
                };
                let name = name!(size);
                let (value, object) = pair!();
                if !assigns || !heap.quick_write(object, name, value) {
                    break;
                }
                stack.pop();
                pc += 1 + size;
            }
            // GetPropDyn
            0x54 => {
                let (object, key) = pair!();
                let value = match key {
                    Value::String(name) => heap.cached_read(object, name),
                    _ => heap.element(object, key),
                };
                let Some(value) = value else { break };
                stack.pop();
                if let Some(top) = stack.last_mut() {
                    *top = value;
                }
                pc += 1;
            }
            // SetPropDyn
            0x55 => {
                let [below @ .., object, key, value] = stack.as_slice() else { break };
                if below.len() < floor || !assigns || !heap.replace_element(object, key, value) {
                    break;
                }
                if let Some(value) = stack.pop() {
                    stack.truncate(stack.len() - 2);
                    stack.push(value);
                }
                pc += 1;
            }
            _ => break,
        }
        left -= 1;
        if native && chunk.native.takes_over(pc) {
            break;
        }
    }
    (pc, budget - left)
}
