use super::types::{BuiltinResult, VmError};
use crate::ir::bytecode::BytecodeChunk;
use crate::runtime::builtins;
use crate::runtime::{Heap, Value};

#[inline(always)]
pub(crate) fn read_u8(code: &[u8], pc: usize) -> u8 {
    debug_assert!(pc < code.len());
    // SAFETY: Loop exits when pc >= code.len(); each opcode consumes correct operand bytes.
    unsafe { *code.get_unchecked(pc) }
}

#[inline(always)]
pub(crate) fn read_i16(code: &[u8], pc: usize) -> i16 {
    debug_assert!(pc + 1 < code.len());
    // SAFETY: Callers ensure pc+1 valid; each opcode consumes correct operand bytes.
    unsafe { i16::from_le_bytes(*(code.as_ptr().add(pc) as *const [u8; 2])) }
}

#[inline(always)]
pub(crate) fn read_u32(code: &[u8], pc: usize) -> u32 {
    u32::from_le_bytes([code[pc], code[pc + 1], code[pc + 2], code[pc + 3]])
}

pub(crate) fn read_u16(code: &[u8], pc: usize) -> u16 {
    debug_assert!(pc + 1 < code.len());
    // SAFETY: Callers ensure pc+1 valid; each opcode consumes correct operand bytes.
    unsafe { u16::from_le_bytes(*(code.as_ptr().add(pc) as *const [u8; 2])) }
}

/// Calls a builtin on arguments that stay where they are.
#[inline]
pub(crate) fn call_builtin(id: u32, args: &mut [Value], ctx: &mut builtins::BuiltinContext) -> Result<Value, builtins::BuiltinError> {
    // String and Number (and Boolean) methods work on a wrapper's primitive.
    let unwraps = builtins::traits(id) & (builtins::UNWRAPS_TEXT | builtins::UNWRAPS_NUMBER);
    if unwraps != 0
        && let Some(&Value::Object(receiver)) = args.first()
        && let Some(primitive) = ctx.heap.wrapped_primitive(receiver)
        && (unwraps == builtins::UNWRAPS_TEXT || matches!(primitive, Value::Int(_) | Value::Number(_) | Value::Bool(_)))
        && ctx.heap.builtin_takes_receiver(id)
    {
        args[0] = primitive;
    }
    builtins::dispatch(id, args, ctx)
}

pub(crate) fn execute_builtin(
    builtin_id: u32,
    argc: usize,
    stack: &mut Vec<Value>,
    ctx: &mut builtins::BuiltinContext,
) -> Result<BuiltinResult, VmError> {
    let stack_len = stack.len();
    let start = stack_len.checked_sub(argc).ok_or(VmError::StackUnderflow { chunk_index: 0, pc: 0, opcode: 0, stack_len })?;
    let result = call_builtin(builtin_id, &mut stack[start..], ctx);
    stack.truncate(start);
    Ok(result.map_or_else(BuiltinResult::from, BuiltinResult::Push))
}

impl From<builtins::BuiltinError> for BuiltinResult {
    fn from(error: builtins::BuiltinError) -> Self {
        match error {
            builtins::BuiltinError::Throw(thrown) => Self::Throw(thrown),
            builtins::BuiltinError::Invoke { callee, this_arg, args, new_object } => Self::Invoke { callee, this_arg, args, new_object },
            builtins::BuiltinError::ResumeGenerator { gen_id, sent_value, throwing } => Self::ResumeGenerator { gen_id, sent_value, throwing },
        }
    }
}

/// Pop `argc` values from the stack, returning them in left-to-right order.
/// Uses `split_off` to avoid individual pops and reversal.
#[inline(always)]
pub(crate) fn pop_args(stack: &mut Vec<Value>, argc: usize) -> Result<Vec<Value>, VmError> {
    if argc == 0 {
        return Ok(Vec::new());
    }
    let start = stack
        .len()
        .checked_sub(argc)
        .ok_or(VmError::StackUnderflow {
            chunk_index: 0,
            pc: 0,
            opcode: 0,
            stack_len: stack.len(),
        })?;
    Ok(stack.split_off(start))
}

/// Build the locals vec for a callee from the provided arguments.
/// Handles rest parameters by collecting trailing args into a heap array.
#[inline(always)]
pub(crate) fn setup_callee_locals(
    chunk: &BytecodeChunk,
    args: &[Value],
    callee: Option<Value>,
    heap: &mut Heap,
) -> Vec<Value> {
    let mut locals = vec![Value::Undefined; chunk.num_locals as usize];
    match chunk.rest_param_index {
        Some(r) => {
            let r = r as usize;
            let copy_len = args.len().min(r).min(locals.len());
            if copy_len > 0 {
                locals[..copy_len].clone_from_slice(&args[..copy_len]);
            }
            if r < locals.len() {
                let rest_id = heap.alloc_array();
                if r < args.len() {
                    heap.array_push_values(rest_id, &args[r..]);
                }
                locals[r] = Value::Array(rest_id);
            }
        }
        None => {
            let copy_len = args.len().min(chunk.param_slots as usize).min(locals.len());
            if copy_len > 0 {
                locals[..copy_len].clone_from_slice(&args[..copy_len]);
            }
        }
    }
    if let Some(arguments_slot) = chunk.arguments_slot.map(|slot| slot as usize)
        && arguments_slot < locals.len()
    {
        let arguments_object_id = heap.alloc_arguments_object(args, callee, chunk.unmapped_arguments);
        locals[arguments_slot] = Value::Object(arguments_object_id);
    }
    locals
}
