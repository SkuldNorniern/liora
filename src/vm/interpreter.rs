use crate::runtime::heap::captures::Captures;
use crate::runtime::JsStr;
#[cfg(test)]
use crate::ir::bytecode::Opcode;
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::builtins;
use crate::runtime::builtins::native_call::{Catch, Hint, Link, NativeStep, Then, needs_to_primitive, to_primitive_with};
use crate::runtime::{Heap, Value};
use std::collections::VecDeque;
use crate::fast_hash::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::calls::{execute_builtin, pop_args, read_i16, read_u8, read_u16, read_u32, setup_callee_locals};
use super::ops::{bitwise_not, operand_error, primitive_binary, update_value, uint32_value, int_rem, 
    add_values, div_values, gt_values, gte_values, in_check, instanceof_check, is_nullish,
    is_truthy, loose_eq, lt_values, lte_values, mod_values, mul_values, pow_values, strict_eq,
    sub_values, value_to_prop_key_with_heap, int_add, int_mul, int_sub,
};
use super::props::{GetPropCache, resolve_get_prop};
use super::tiering::{JitTiering, JitTieringStats};
use super::types::{BuiltinResult, Completion, Program, VmError};

#[derive(Clone)]
struct Frame {
    id: usize,
    chunk_index: usize,
    is_dynamic: bool,
    pc: usize,
    stack_base: usize,
    num_locals: usize,
    this_value: Value,
    rethrow_after_finally: bool,
    new_object: Option<usize>,
    /// `new.target` of this call: the constructor for `new`, undefined otherwise.
    new_target: Value,
    /// DynamicFunction id for this frame, used for capture write-back.
    dynamic_function_id: Option<usize>,
    /// Set when this frame is executing a generator body. Index into heap.generator_states.
    generator_id: Option<usize>,
    /// Whether this frame is executing an async function body.
    is_async: bool,
}

/// The chains of continuations waiting on frames, by frame id. Newer frames have higher ids and
/// mostly end first, so what is looked for is near the end.
#[derive(Default)]
struct Chains(Vec<(usize, Vec<Link>)>);

impl Chains {
    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline(always)]
    fn place(&self, frame: usize) -> Option<usize> {
        self.0.iter().rposition(|(id, _)| *id <= frame).filter(|&at| self.0[at].0 == frame)
    }

    #[inline(always)]
    fn holds(&self, frame: usize) -> bool {
        self.place(frame).is_some()
    }

    fn insert(&mut self, frame: usize, chain: Vec<Link>) {
        let at = self.0.iter().rposition(|(id, _)| *id < frame).map_or(0, |at| at + 1);
        self.0.insert(at, (frame, chain));
    }

    /// Adds what the waiting continuations hold; false when one cannot tell.
    fn held(&self, out: &mut Vec<Value>) -> bool {
        self.0.iter().flat_map(|(_, chain)| chain).all(|link| link.held(out))
    }

    fn walks(&self, out: &mut Vec<Value>) {
        for link in self.0.iter().flat_map(|(_, chain)| chain) {
            if let Then::Turns(turns) = &link.then {
                turns.walks(out);
            }
        }
    }

    #[inline(always)]
    fn remove(&mut self, frame: usize) -> Option<Vec<Link>> {
        let at = self.place(frame)?;
        Some(self.0.remove(at).1)
    }
}

/// Mutable execution state for one run. Shared boundary for interpreter and (future) JIT:
/// same heap + program + state so JIT can run a chunk and return into this state.
struct RunState<'a> {
    stack: Vec<Value>,
    frames: Vec<Frame>,
    chunks_stack: Vec<Rc<BytecodeChunk>>,
    /// The `new.target` the next call made by `super(...)` passes on.
    pending_new_target: Option<Value>,
    /// Set by `DefineNext`: the next `SetProp`/`SetPropDyn` defines the property (class members) rather than assigning it.
    define_next: bool,
    /// The key of the instruction that runs again is already a primitive, on top of the stack.
    key_converted: Option<(usize, usize)>,
    tiering: JitTiering,
    next_frame_id: usize,
    /// Frames whose return value is dropped (setters called by assignment).
    discard_returns: HashSet<usize>,
    /// Frames of proxy traps whose answer is checked against the target on return.
    strict_traps: HashMap<usize, TrapCheck>,
    /// Native continuations waiting on a frame's return, innermost last.
    native_chains: Chains,
    /// Whether compiled code may run.
    native: bool,
    /// What is left of the calls builtins make in compiled code before interrupts are looked at.
    call_fuel: i64,
    /// What a builtin run by the top frame's compiled code left to do.
    asked: Option<builtins::BuiltinError>,
    /// Set when a call threw instead of producing a value.
    call_threw: bool,
    /// While a waiting chain can catch, a builtin's synchronous throw is
    /// kept here for it instead of unwinding the script.
    intercept_throws: bool,
    intercepted: Option<Value>,
    /// A value to throw in the top frame before its next instruction: a
    /// generator or async function resumed by throwing.
    pending_throw: Option<Value>,
    /// Set by resuming a generator with `return`; read by the `ResumeIsReturn`
    /// op that follows the `yield` it resumes.
    resume_return: bool,
    /// The next `yield` passes its operand on as the iterator result.
    yield_raw: bool,
    jit_report: Option<&'a mut JitTieringStats>,
}

impl<'a> Drop for RunState<'a> {
    fn drop(&mut self) {
        if let Some(report) = self.jit_report.take() {
            *report = self.tiering.stats();
        }
    }
}

impl<'a> RunState<'a> {
    #[inline(always)]
    fn allocate_frame_id(&mut self) -> usize {
        let id = self.next_frame_id;
        self.next_frame_id += 1;
        id
    }

    /// Assigns the variable in `slot`, in its cell when closures share it.
    #[inline(always)]
    fn set_local_at(&mut self, stack_base: usize, num_locals: usize, slot: usize, v: Value, heap: &mut Heap) {
        if slot < num_locals
            && let Some(local) = self.stack.get_mut(stack_base + slot)
        {
            heap.assign_local(local, v);
        }
    }

    /// Puts what a function closes over into the slots of its new frame.
    #[inline(always)]
    fn place_captures(&mut self, stack_base: usize, num_locals: usize, function: usize, heap: &Heap) {
        for (slot, cell) in heap.captures(function) {
            if slot < num_locals
                && let Some(local) = self.stack.get_mut(stack_base + slot)
            {
                *local = Value::Cell(cell);
            }
        }
    }

    /// The code of a script function that a new frame can run at once.
    #[inline(always)]
    fn enterable<'p>(&self, program: &'p Program, heap: &'p Heap, callee: &Value) -> Option<&'p BytecodeChunk> {
        let chunk: &BytecodeChunk = match *callee {
            Value::DynamicFunction(function) => {
                let chunk = heap.dynamic_chunks.get(function)?;
                if !self.tiering.is_off() && !dynamic_chunk_has_captures(heap, function, chunk) {
                    return None;
                }
                chunk
            }
            Value::Function(function) if self.tiering.is_off() => program.chunks.get(function)?,
            _ => return None,
        };
        (!chunk.is_generator && chunk.later.is_none()).then_some(chunk)
    }

    /// Whether `callee` is a class constructor that a call without `new` reaches.
    #[inline(always)]
    fn refuses_call(&self, program: &Program, heap: &Heap, callee: &Value) -> bool {
        let chunk = match *callee {
            Value::Function(function) => program.chunks.get(function),
            Value::DynamicFunction(function) => heap.dynamic_chunks.get(function).map(|chunk| &**chunk),
            _ => None,
        };
        self.pending_new_target.is_none() && chunk.is_some_and(|chunk| chunk.class_constructor)
    }

    /// Makes `f.call(this, ...)` and `f.apply(this, list)` the call of `f` itself: `f` is at `at`
    /// with `argc` arguments two places on. The arguments it has then, or `None` with nothing
    /// changed when `f` or the list needs more than that.
    fn call_directly(&mut self, program: &Program, heap: &Heap, at: usize, argc: usize) -> Option<usize> {
        let Value::Builtin(id) = self.stack[at + 1] else { return None };
        let applies = builtins::traits(id) & builtins::FUNCTION_APPLY != 0;
        if !applies && builtins::traits(id) & builtins::FUNCTION_CALL == 0 {
            return None;
        }
        self.enterable(program, heap, &self.stack[at])?;
        if self.refuses_call(program, heap, &self.stack[at]) {
            return None;
        }
        if !applies || argc < 2 {
            self.stack.swap(at, at + 1);
            if argc == 0 {
                self.stack[at] = Value::Undefined;
                return Some(0);
            }
            self.stack.swap(at, at + 2);
            self.stack.remove(at + 2);
            if applies {
                self.stack.truncate(at + 2);
            }
            return Some(if applies { 0 } else { argc - 1 });
        }
        let list = match self.stack[at + 3] {
            Value::Undefined | Value::Null => Vec::new(),
            Value::Array(array) => heap.plain_elements(array).filter(|elements| elements.len() <= LONGEST_LIST)?.to_vec(),
            Value::Object(object) => heap.arguments_values(object)?,
            _ => return None,
        };
        self.stack.swap(at, at + 1);
        self.stack.swap(at, at + 2);
        self.stack.truncate(at + 2);
        let count = list.len();
        self.stack.extend(list);
        Some(count)
    }

    /// Enters a script function called with `argc` arguments on top of the stack, below them the
    /// function and its `this`: the arguments become the first locals of the new frame. `false`,
    /// with nothing changed, when the call needs more than that.
    #[inline(always)]
    fn enter_plain_call(&mut self, program: &Program, heap: &mut Heap, argc: usize) -> bool {
        let Some(at) = self.stack.len().checked_sub(argc + 2) else { return false };
        if matches!(self.stack[at + 1], Value::Builtin(_)) && self.call_directly(program, heap, at, argc).is_none() {
            return false;
        }
        if self.enterable(program, heap, &self.stack[at + 1]).is_none()
            && !(heap.make_ready(&self.stack[at + 1]) && self.enterable(program, heap, &self.stack[at + 1]).is_some())
        {
            return false;
        }
        if self.refuses_call(program, heap, &self.stack[at + 1]) {
            return false;
        }
        let this_value = std::mem::replace(&mut self.stack[at], Value::Undefined);
        self.enter(program, heap, at, this_value, None);
        true
    }

    /// Whether `super(...)` is calling this builtin as its parent constructor, which asks for `new.target` itself.
    /// A proxy or host function passes `new.target` on to what it wraps.
    #[inline]
    fn takes_super_construct(&mut self, builtin: u32, passes_on: bool, heap: &mut Heap) -> bool {
        if passes_on || self.pending_new_target.is_none() || builtins::function_proto::calls_its_target(builtin) {
            return false;
        }
        let target = self.pending_new_target.take();
        if builtins::collections::constructs(builtin) {
            heap.collection_target = target;
        }
        true
    }

    /// Enters the constructor that `new` calls with `argc` arguments, below them the function.
    /// `false`, with nothing changed, when it is not a script function that constructs.
    #[inline(always)]
    fn enter_plain_construct(&mut self, program: &Program, heap: &mut Heap, argc: usize) -> bool {
        let Some(at) = self.stack.len().checked_sub(argc + 1) else { return false };
        heap.make_ready(&self.stack[at]);
        let Some(chunk) = self.enterable(program, heap, &self.stack[at]) else { return false };
        if chunk.is_async || chunk.no_construct {
            return false;
        }
        let prototype = match self.stack[at] {
            Value::DynamicFunction(function) => heap.ensure_dynamic_function_prototype(function),
            Value::Function(function) => heap.ensure_function_prototype(function),
            _ => return false,
        };
        let object = heap.alloc_object_with_prototype(Some(prototype));
        // The place below the function that a call has for `this`.
        self.stack.insert(at, Value::Undefined);
        self.enter(program, heap, at, Value::Object(object), Some(object));
        true
    }

    /// Moves what is above `first` down to `at`, over places that hold `undefined`, and fills up
    /// with `undefined` to `num_locals` places.
    #[inline(always)]
    fn make_room(&mut self, at: usize, first: usize, num_locals: usize) {
        let kept = self.stack.len() - first;
        assert!(at <= first && kept <= num_locals);
        debug_assert!(self.stack[at..first].iter().all(|value| matches!(value, Value::Undefined)));
        self.stack.reserve((at + num_locals).saturating_sub(self.stack.len()));
        // SAFETY: the places from `at` to `at + num_locals` are within the reserved room, those moved
        // over need no drop, and every place below the new length is written before it is set.
        unsafe {
            let base = self.stack.as_mut_ptr().add(at);
            self.stack.set_len(at);
            std::ptr::copy(base.add(first - at), base, kept);
            for slot in kept..num_locals {
                base.add(slot).write(Value::Undefined);
            }
            self.stack.set_len(at + num_locals);
        }
    }

    /// Fills the locals of a function that collects arguments: in an array, in its `arguments`, or both.
    #[inline(never)]
    fn collect_arguments(
        &mut self,
        heap: &mut Heap,
        at: usize,
        num_locals: usize,
        callee: &Value,
        (rest, arguments, params, is_strict): (Option<u32>, Option<u32>, u32, bool),
    ) {
        let first = at + 2;
        let local = |slot: Option<u32>| slot.map(|slot| slot as usize).filter(|slot| *slot < num_locals);
        let array = local(rest).map(|slot| {
            let array = heap.alloc_array();
            if let Some(values) = self.stack.get(first + slot..) {
                heap.array_push_values(array, values);
            }
            (slot, Value::Array(array))
        });
        let object = local(arguments).map(|slot| {
            (slot, Value::Object(heap.alloc_arguments_object(&self.stack[first..], Some(callee.clone()), is_strict)))
        });
        let taken = rest.unwrap_or(params) as usize;
        self.stack.truncate(first + taken.min(num_locals));
        self.make_room(at, first, num_locals);
        for (slot, value) in [array, object].into_iter().flatten() {
            self.stack[at + slot] = value;
        }
    }

    /// The frame of an enterable function at `at + 1`, whose arguments are above it.
    #[inline(always)]
    fn enter(&mut self, program: &Program, heap: &mut Heap, at: usize, this_value: Value, new_object: Option<usize>) {
        let callee = std::mem::replace(&mut self.stack[at + 1], Value::Undefined);
        let (chunk_index, function) = match callee {
            Value::DynamicFunction(function) => {
                self.chunks_stack.push(Rc::clone(&heap.dynamic_chunks[function]));
                (self.chunks_stack.len() - 1, Some(function))
            }
            Value::Function(function) => (function, None),
            _ => unreachable!("only script functions are enterable"),
        };
        let chunk: &BytecodeChunk = match function {
            Some(_) => &self.chunks_stack[chunk_index],
            None => program.chunks.get(chunk_index).expect("the function was enterable"),
        };
        let (num_locals, is_async) = (chunk.num_locals as usize, chunk.is_async);
        let first = at + 2;
        if chunk.rest_param_index.is_some() || chunk.arguments_slot.is_some() {
            if heap.has_realms() {
                heap.enter_realm(heap.function_realm(&callee));
            }
            let shape = (chunk.rest_param_index, chunk.arguments_slot, chunk.param_slots, chunk.unmapped_arguments);
            self.collect_arguments(heap, at, num_locals, &callee, shape);
        } else {
            self.stack.truncate(first + (chunk.param_slots as usize).min(num_locals));
            self.make_room(at, first, num_locals);
        }
        if let Some(function) = function {
            self.place_captures(at, num_locals, function, heap);
        }
        let id = self.allocate_frame_id();
        self.frames.push(Frame {
            id,
            chunk_index,
            is_dynamic: function.is_some(),
            pc: 0,
            stack_base: at,
            num_locals,
            this_value,
            rethrow_after_finally: false,
            new_object,
            new_target: if new_object.is_some() { callee } else { self.pending_new_target.take().unwrap_or(Value::Undefined) },
            dynamic_function_id: function,
            generator_id: None,
            is_async,
        });
    }

    /// Lets go of the operands of the builtin called at `pc`, which left `asked` to the interpreter.
    fn take_asked(&mut self, chunk: &BytecodeChunk, pc: usize, asked: super::native::Asked) -> builtins::BuiltinError {
        let operands = match chunk.code[pc] {
            0x41 => chunk.code[pc + 2] as usize,
            0x45 => chunk.code[pc + 3] as usize,
            _ => chunk.code[pc + 1] as usize + 2,
        };
        self.stack.truncate(self.stack.len().saturating_sub(operands));
        match asked {
            super::native::Asked::Error(error) => error,
            super::native::Asked::Panic(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// Calls a script function for a builtin when it has compiled code.
    fn call_compiled(&mut self, program: &Program, heap: &mut Heap, callee: &Value, this_arg: &Value, mut args: Vec<Value>) -> Compiled {
        let ready = self.native
            && self.call_fuel > 1
            && self.pending_new_target.is_none()
            && !self.define_next
            && self.tiering.is_off()
            && self.frames.len() < MAX_CALL_DEPTH
            && heap.remaining_steps.is_none()
            && !heap.over_limit()
            && !heap.has_realms();
        if !ready {
            return Compiled::Refused(args);
        }
        let chunk: *const BytecodeChunk = match *callee {
            Value::DynamicFunction(function) => heap.dynamic_chunks.get(function).map_or(std::ptr::null(), |chunk| &**chunk),
            Value::Function(function) => program.chunks.get(function).map_or(std::ptr::null(), |chunk| chunk),
            _ => std::ptr::null(),
        };
        // SAFETY: the callee keeps its chunk.
        let Some(code) = (unsafe { chunk.as_ref() }).and_then(|chunk| chunk.native.code()).filter(|code| code.plain_call) else {
            return Compiled::Refused(args);
        };
        let (at, count) = (self.stack.len(), args.len());
        self.stack.reserve(count + 2 + code.num_locals + code.max_depth + NESTED_ROOM);
        self.stack.extend([this_arg.clone(), callee.clone()]);
        self.stack.append(&mut args);
        let mut context = super::native::Context {
            heap,
            fuel: self.call_fuel,
            this: this_arg,
            new_target: &Value::Undefined,
            returning: 0,
            constructs: 0,
            within_generator: false,
            cells: heap.capture_cells.as_ptr(),
            objects: heap.objects_place(),
            arrays: heap.arrays_place(),
            program,
            asked: None,
            levels: MOST_NESTED.min(MAX_CALL_DEPTH - self.frames.len()) as i64,
            // SAFETY: the end of the vector's room.
            end: unsafe { self.stack.as_ptr().add(self.stack.capacity()) },
            stopped: Vec::new(),
        };
        // SAFETY: the operands are at `at`, with room for the function's locals and operands.
        let called = unsafe {
            self.stack.set_len(at);
            let operands = self.stack.as_mut_ptr().add(at);
            super::native::call(&mut context, operands, count)
        };
        self.call_fuel = context.fuel;
        let (stopped, asked) = (context.stopped, context.asked);
        match called {
            super::native::Called::Value(value) => Compiled::Value(value),
            super::native::Called::Refused => {
                // SAFETY: nothing took the operands.
                unsafe { self.stack.set_len(at + 2 + count) };
                args.extend(self.stack.drain(at + 2..));
                self.stack.truncate(at);
                Compiled::Refused(args)
            }
            super::native::Called::Stopped => {
                let frame = self.next_frame_id;
                let mut top = (chunk, 0);
                for call in stopped.into_iter().rev() {
                    top = (call.chunk, call.pc);
                    self.add_frame(heap, call);
                }
                if let Some(asked) = asked {
                    // SAFETY: as above.
                    let error = self.take_asked(unsafe { &*top.0 }, top.1, asked);
                    self.asked = Some(error);
                }
                Compiled::Entered { frame }
            }
        }
    }

    /// The frame of a call that compiled code made itself, whose locals and operands are in place.
    fn add_frame(&mut self, heap: &Heap, call: super::native::Stopped) {
        let function = match call.callee {
            Value::DynamicFunction(function) => Some(function),
            _ => None,
        };
        let chunk_index = match call.callee {
            Value::Function(function) => function,
            _ => {
                self.chunks_stack.extend(function.map(|function| Rc::clone(&heap.dynamic_chunks[function])));
                self.chunks_stack.len() - 1
            }
        };
        // SAFETY: the locals are in the stack's room, and the code left `depth` operands above them.
        let (stack_base, num_locals) = unsafe {
            let base = call.locals.offset_from(self.stack.as_ptr()) as usize;
            let num_locals = (*call.chunk).num_locals as usize;
            self.stack.set_len(base + num_locals + call.depth);
            (base, num_locals)
        };
        let id = self.allocate_frame_id();
        self.frames.push(Frame {
            id,
            chunk_index,
            is_dynamic: function.is_some(),
            pc: call.pc,
            stack_base,
            num_locals,
            this_value: call.this_value,
            rethrow_after_finally: false,
            new_object: call.new_object,
            new_target: if call.new_object.is_some() { call.callee } else { Value::Undefined },
            dynamic_function_id: function,
            generator_id: None,
            is_async: false,
        });
    }

    /// Returns from a frame entered by a plain call: its value goes to the caller's operands.
    /// `false`, with nothing changed, for any other frame.
    #[inline(always)]
    fn leave_plain_call(&mut self) -> bool {
        let Some(frame) = self.frames.last() else { return false };
        if self.frames.len() == 1
            || frame.is_async
            || frame.generator_id.is_some()
            // A derived constructor's `this` may be another object, or missing.
            || match frame.new_object {
                Some(made) => !matches!(frame.this_value, Value::Object(this) if this == made),
                None => !matches!(frame.new_target, Value::Undefined),
            }
            || !self.discard_returns.is_empty()
            || !self.strict_traps.is_empty()
            || (!self.native_chains.is_empty() && self.native_chains.holds(frame.id))
        {
            return false;
        }
        let base = frame.stack_base;
        let value = if self.stack.len() > base + frame.num_locals { self.stack.pop() } else { None };
        if frame.is_dynamic {
            self.chunks_stack.pop();
        }
        let made = self.frames.pop().and_then(|frame| frame.new_object);
        self.stack.truncate(base);
        let value = value.unwrap_or(Value::Undefined);
        self.stack.push(match made {
            Some(object) if value.is_primitive() => Value::Object(object),
            _ => value,
        });
        true
    }

    /// Every value this run holds, or `None` when some are out of sight: native code waiting for a
    /// call that does not name its own, and compiled code is known by function slots a collection reuses.
    fn values(&self) -> Option<Vec<Value>> {
        if !self.tiering.is_off() {
            return None;
        }
        let mut values = self.stack.clone();
        if !self.native_chains.held(&mut values) {
            return None;
        }
        values.extend([&self.pending_new_target, &self.intercepted, &self.pending_throw].into_iter().flatten().cloned());
        values.extend(self.strict_traps.values().flat_map(|check| check.args.iter().cloned()));
        for frame in &self.frames {
            values.extend([frame.this_value.clone(), frame.new_target.clone()]);
            values.extend(frame.new_object.map(Value::Object));
            values.extend(frame.dynamic_function_id.map(Value::DynamicFunction));
            values.extend(frame.generator_id.map(Value::Generator));
        }
        for chunk in &self.chunks_stack {
            values.extend(chunk.constants.iter().filter_map(|constant| match constant {
                ConstEntry::DynamicFunction(function) => Some(Value::DynamicFunction(*function)),
                _ => None,
            }));
        }
        Some(values)
    }

    fn throw_into_handler_slot(&mut self, slot: usize, v: Value, is_fin: bool, hpc: usize, heap: &mut Heap) {
        let frame_idx = self.frames.len().saturating_sub(1);
        if let Some(f) = self.frames.get(frame_idx) {
            let (base, locals) = (f.stack_base, f.num_locals);
            self.set_local_at(base, locals, slot, v, heap);
        }
        if let Some(f) = self.frames.get_mut(frame_idx) {
            f.rethrow_after_finally = is_fin;
            f.pc = hpc;
            self.stack.truncate(f.stack_base + f.num_locals);
        }
    }
}

enum ActiveChunk<'a> {
    Program(&'a BytecodeChunk),
    Dynamic(Rc<BytecodeChunk>),
}

impl<'a> ActiveChunk<'a> {
    #[inline(always)]
    fn as_chunk(&self) -> &BytecodeChunk {
        match self {
            Self::Program(chunk) => chunk,
            Self::Dynamic(chunk) => chunk.as_ref(),
        }
    }
}

#[inline(always)]
fn resolve_active_chunk<'a>(
    program: &'a Program,
    state: &RunState<'_>,
    chunk_index: usize,
    is_dynamic: bool,
) -> Result<ActiveChunk<'a>, VmError> {
    if is_dynamic {
        let chunk = state
            .chunks_stack
            .get(chunk_index)
            .cloned()
            .ok_or(VmError::InvalidConstIndex(chunk_index))?;
        Ok(ActiveChunk::Dynamic(chunk))
    } else {
        let chunk = program
            .chunks
            .get(chunk_index)
            .ok_or(VmError::InvalidConstIndex(chunk_index))?;
        Ok(ActiveChunk::Program(chunk))
    }
}

#[inline(always)]
fn dynamic_chunk_has_captures(heap: &Heap, dynamic_index: usize, chunk: &BytecodeChunk) -> bool {
    !chunk.captured_names.is_empty()
        || heap
            .dynamic_captures
            .get(dynamic_index)
            .is_some_and(|captures| !captures.is_empty())
}

#[inline(always)]
fn current_arguments_object_id(
    state: &RunState<'_>,
    chunk: &BytecodeChunk,
    stack_base: usize,
    num_locals: usize,
    heap: &Heap,
) -> Option<usize> {
    let arguments_slot = chunk.arguments_slot? as usize;
    if arguments_slot >= num_locals {
        return None;
    }
    match state.stack.get(stack_base + arguments_slot).map(|local| heap.local(local)) {
        Some(Value::Object(arguments_object_id)) => Some(*arguments_object_id),
        _ => None,
    }
}

#[inline(always)]
fn mapped_argument_slot(chunk: &BytecodeChunk, argument_index: usize) -> Option<usize> {
    chunk
        .mapped_arguments_slots
        .get(argument_index)
        .and_then(|slot| *slot)
        .map(|slot| slot as usize)
}

#[inline(always)]
fn argument_index_from_key(key: &str) -> Option<usize> {
    if key.is_empty() || !key.as_bytes().iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse::<usize>().ok()
}

#[inline(always)]
fn sync_mapped_arguments_from_local(
    state: &mut RunState<'_>,
    chunk: &BytecodeChunk,
    stack_base: usize,
    num_locals: usize,
    local_slot: usize,
    local_value: &Value,
    heap: &mut Heap,
) {
    let Some(arguments_object_id) =
        current_arguments_object_id(state, chunk, stack_base, num_locals, heap)
    else {
        return;
    };
    for (argument_index, mapped_slot) in chunk.mapped_arguments_slots.iter().enumerate() {
        if mapped_slot.map(|slot| slot as usize) != Some(local_slot) {
            continue;
        }
        let argument_key = argument_index.to_string();
        if heap.object_has_own_property(arguments_object_id, &argument_key) && crate::runtime::builtins::arguments_map::is_mapped(heap, arguments_object_id, argument_index) {
            heap.set_prop(arguments_object_id, &argument_key, local_value.clone());
        }
    }
}

#[inline(always)]
fn sync_mapped_local_from_arguments(
    state: &mut RunState<'_>,
    chunk: &BytecodeChunk,
    stack_base: usize,
    num_locals: usize,
    target_object_id: usize,
    key: &str,
    value: &Value,
    heap: &mut Heap,
) {
    let Some(arguments_object_id) =
        current_arguments_object_id(state, chunk, stack_base, num_locals, heap)
    else {
        return;
    };
    if target_object_id != arguments_object_id {
        return;
    }
    let Some(argument_index) = argument_index_from_key(key) else {
        return;
    };
    let Some(local_slot) = mapped_argument_slot(chunk, argument_index) else {
        return;
    };
    if !crate::runtime::builtins::arguments_map::is_mapped(heap, arguments_object_id, argument_index) {
        return;
    }
    state.set_local_at(stack_base, num_locals, local_slot, value.clone(), heap);
}

/// An operator on primitives as a step: its value, or the TypeError for operands it refuses.
fn operate(op: u8, a: &Value, b: &Value, heap: &mut Heap, run: impl FnOnce(&Value, &Value) -> Value) -> NativeStep {
    match operand_error(op, a, b) {
        Some(message) => NativeStep::Throw(create_native_error(heap, "TypeError", message.to_string())),
        None => NativeStep::Done(run(a, b)),
    }
}

/// Where the prototype chain of an array or primitive read starts, when the
/// key is not an own property of the value (`None` for other values).
fn inherited_accessor_holder(heap: &Heap, value: &Value, key: &str) -> Option<usize> {
    match value {
        Value::Array(id) if !heap.array_has_own_property(*id, key) => heap.exotic_prototype(value).or_else(|| heap.array_prototype_value().as_object_id()),
        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) => {
            if heap.exotic_object(value).is_some_and(|own| heap.object_has_own_property(own, key)) {
                return None;
            }
            heap.exotic_prototype(value).or_else(|| heap.plain_home(value))
        }
        _ => heap.primitive_prototype(value),
    }
}

#[inline(always)]
fn set_object_property_with_arguments_mapping(
    state: &mut RunState<'_>,
    chunk: &BytecodeChunk,
    stack_base: usize,
    num_locals: usize,
    object_id: usize,
    key: &str,
    value: &Value,
    // The key is a name in the code; its accesses are remembered by the caller.
    named: bool,
    define: bool,
    heap: &mut Heap,
) -> Option<Value> {
    if key == "Symbol.toStringTag"
        && let Value::Object(iterator_constructor_id) = heap.intrinsic("Iterator")
        && let Value::Object(iterator_prototype_id) =
            heap.get_prop(iterator_constructor_id, "prototype")
        && object_id == iterator_prototype_id
    {
        return Some(create_native_error(
            heap,
            "TypeError",
            "Cannot assign to Iterator.prototype[Symbol.toStringTag]".to_string(),
        ));
    }

    if let Some(accessor) = heap.host_accessor(object_id, key) {
        let Some(binding) = accessor.set else {
            return None;
        };
        return crate::host::call_via_host(
            binding,
            &Value::Object(object_id),
            std::slice::from_ref(value),
            heap,
        )
        .err();
    }

    if !(if define { heap.definition_allowed(object_id, key) } else { heap.assignment_allowed(object_id, key) }) {
        // A read-only property or a non-extensible object: strict code throws.
        return chunk.is_strict.then(|| {
            create_native_error(heap, "TypeError", format!("Cannot assign to read only property '{key}' of object"))
        });
    }
    let had_own_property = heap.object_has_own_property(object_id, key);
    if define && heap.own_js_accessor(object_id, key).is_some() {
        use crate::runtime::heap::property_map::attr;
        heap.delete_js_accessor(object_id, key);
        heap.define_own_data(object_id, key, value.clone(), attr::WRITABLE | attr::ENUMERABLE | attr::CONFIGURABLE);
        return None;
    }
    heap.set_prop(object_id, key, value.clone());
    if !named {
        heap.note_written(object_id, key, value);
    }
    if had_own_property {
        sync_mapped_local_from_arguments(
            state, chunk, stack_base, num_locals, object_id, key, value, heap,
        );
    }
    None
}

#[inline(always)]
fn collect_eval_scope_bindings(
    program: &Program,
    state: &RunState<'_>,
    heap: &Heap,
    aliases: &[(String, String)],
) -> (Vec<(String, Value)>, HashMap<String, usize>) {
    let mut bindings_by_name: HashMap<String, (usize, Value)> = HashMap::default();
    for frame in &state.frames {
        let Ok(active_chunk) =
            resolve_active_chunk(program, state, frame.chunk_index, frame.is_dynamic)
        else {
            continue;
        };
        let frame_chunk = active_chunk.as_chunk();
        for (name, slot) in &frame_chunk.named_locals {
            let slot_index = *slot as usize;
            if slot_index >= frame.num_locals {
                continue;
            }
            let absolute_slot = frame.stack_base + slot_index;
            if let Some(value) = state.stack.get(absolute_slot) {
                bindings_by_name.insert(name.to_string(), (absolute_slot, heap.local(value).clone()));
            }
        }
    }

    // Block-scoped bindings visible at the call shadow outer ones by name.
    for (source, scoped) in aliases {
        if let Some(binding) = bindings_by_name.get(scoped).cloned() {
            bindings_by_name.insert(source.clone(), binding);
        }
    }
    bindings_by_name.retain(|name, _| !name.contains('@') && !name.starts_with("__liora_env_scope_slot_"));
    let mut bindings = Vec::with_capacity(bindings_by_name.len());
    let mut writeback_targets = HashMap::with_capacity_and_hasher(bindings_by_name.len(), Default::default());
    for (name, (slot, value)) in bindings_by_name {
        writeback_targets.insert(name.clone(), slot);
        bindings.push((name, value));
    }
    (bindings, writeback_targets)
}

#[inline(always)]
fn sync_eval_scope_bindings_to_stack(
    state: &mut RunState<'_>,
    writeback_targets: &HashMap<String, usize>,
    updated_bindings: Vec<(String, Value)>,
    heap: &mut Heap,
) {
    for (name, updated_value) in updated_bindings {
        let Some(slot) = writeback_targets.get(&name) else {
            continue;
        };
        if let Some(local_slot) = state.stack.get_mut(*slot) {
            heap.assign_local(local_slot, updated_value);
        }
    }
}

#[inline(always)]
fn setup_static_function_locals(
    chunk: &BytecodeChunk,
    args: &[Value],
    function_index: usize,
    heap: &mut Heap,
) -> Vec<Value> {
    setup_callee_locals(chunk, args, Some(Value::Function(function_index)), heap)
}

#[inline(always)]
fn setup_dynamic_function_locals(
    chunk: &BytecodeChunk,
    args: &[Value],
    dynamic_index: usize,
    heap: &mut Heap,
) -> Vec<Value> {
    let callee = Value::DynamicFunction(dynamic_index);
    if heap.has_realms() {
        // The main loop goes back when the call does not happen.
        heap.enter_realm(heap.function_realm(&callee));
    }
    setup_callee_locals(
        chunk,
        args,
        Some(callee),
        heap,
    )
}

/// `apply` lists longer than this take the general path.
const LONGEST_LIST: usize = 1_000;
const CHECK_INTERVAL_MASK: u32 = CHECK_INTERVAL - 1;
/// Nested calls a script may make before `RangeError`.
const MAX_CALL_DEPTH: usize = 10_000;
/// Heap values one test262 test may allocate.
pub(crate) const TEST262_MAX_BYTES: usize = 768 << 20;

pub fn interpret(chunk: &BytecodeChunk) -> Result<Completion, VmError> {
    let program = Program {
        chunks: std::rc::Rc::new(crate::vm::ChunkTable::from(vec![chunk.clone()])),
        entry: 0,
        init_entry: None,
        global_funcs: Vec::new(),
            nested: None,
        };
    interpret_program(&program)
}

pub fn interpret_program(program: &Program) -> Result<Completion, VmError> {
    interpret_program_with_trace(program, false)
}

pub fn interpret_program_with_limit(
    program: &Program,
    trace: bool,
    step_limit: Option<u64>,
) -> Result<Completion, VmError> {
    let (result, _, _) = interpret_program_with_trace_and_limit(
        program, trace, step_limit, None, false, false, true, false,
    );
    result
}

pub fn interpret_program_with_limit_and_cancel(
    program: &Program,
    trace: bool,
    step_limit: Option<u64>,
    cancel: Option<&AtomicBool>,
    test262_mode: bool,
    enable_infinite_loop_detection: bool,
) -> (Result<Completion, VmError>, Heap) {
    let (result, heap, _) = interpret_program_with_trace_and_limit(
        program,
        trace,
        step_limit,
        cancel,
        test262_mode,
        false,
        true,
        enable_infinite_loop_detection,
    );
    (result, heap)
}

pub fn interpret_program_with_limit_and_cancel_and_stats(
    program: &Program,
    trace: bool,
    step_limit: Option<u64>,
    cancel: Option<&AtomicBool>,
    test262_mode: bool,
    compat_mode: bool,
    enable_jit: bool,
    enable_infinite_loop_detection: bool,
) -> (Result<Completion, VmError>, Heap, Option<JitTieringStats>) {
    interpret_program_with_trace_and_limit(
        program,
        trace,
        step_limit,
        cancel,
        test262_mode,
        compat_mode,
        enable_jit,
        enable_infinite_loop_detection,
    )
}

pub fn interpret_program_with_trace(program: &Program, trace: bool) -> Result<Completion, VmError> {
    let (result, _, _) = interpret_program_with_trace_and_limit(
        program, trace, None, None, false, false, true, false,
    );
    result
}

#[cold]
fn trace_op(pc: usize, op: u8) {
    let opname = crate::ir::disasm::opcode_name(op);
    eprintln!("  {:04}  {}", pc, opname);
}

/// A function's `prototype` object exists from the start in JS; here it is
/// made the first time anything reads it, so `F.prototype.m = ...` before
/// any `new F()` lands on the object instances will use.
#[inline(always)]
fn ensure_prototype_for_read(obj: &Value, key: &str, program: &Program, heap: &mut Heap) {
    if key != "prototype" {
        return;
    }
    match obj {
        Value::Function(index) => {
            if program.chunks.get(*index).is_none_or(|chunk| chunk.has_prototype()) {
                heap.ensure_function_prototype(*index);
            }
        }
        Value::DynamicFunction(index) => {
            if heap.dynamic_chunks.get(*index).is_none_or(|chunk| chunk.has_prototype()) {
                heap.ensure_dynamic_function_prototype(*index);
            }
        }
        _ => {}
    }
}

/// For a failed method call: what the method was looked up on.
fn receiver_note(receiver: &Value) -> String {
    match receiver {
        Value::Undefined => String::new(),
        other => format!("; receiver is {}", other.type_name_for_error()),
    }
}

/// The "is not a function" message for the call at `pc`: V8 style with the
/// callee's source text when the compiler named it, else `fallback`.
fn named_not_callable(chunk: &BytecodeChunk, pc: usize, fallback: &str) -> String {
    match chunk.callee_names.iter().find(|(at, _)| *at as usize == pc) {
        Some((_, name)) => format!("{name} is not a function"),
        None => fallback.to_string(),
    }
}

fn not_callable_error(chunk: &BytecodeChunk, pc: usize, callee: &Value, receiver: &Value) -> String {
    named_not_callable(
        chunk,
        pc,
        &format!("callee is not a function (got {}){}", callee.type_name_for_error(), receiver_note(receiver)),
    )
}

/// `arr.length = v` for a value that is not an array length: a RangeError.
fn invalid_array_length(heap: &mut Heap, key: &str, value: &Value) -> Option<Value> {
    if key != "length" {
        return None;
    }
    let invalid = |n: f64| n.is_nan() || n.fract() != 0.0 || n < 0.0 || n >= 4_294_967_296.0;
    let invalid = match value {
        Value::Int(n) => *n < 0,
        Value::Number(n) => invalid(*n),
        Value::Undefined => true,
        Value::String(text) => !text.trim().is_empty() && invalid(text.trim().parse::<f64>().unwrap_or(f64::NAN)),
        _ => false,
    };
    invalid.then(|| create_native_error(heap, "RangeError", "Invalid array length".to_string()))
}

#[cold]
#[inline(never)]
fn primitive_store_error(heap: &mut Heap, key: &str) -> Value {
    create_native_error(heap, "TypeError", format!("Cannot create property '{key}' on a primitive value"))
}

#[cold]
#[inline(never)]
fn nullish_store_error(heap: &mut Heap, base: &Value, key: &str) -> Value {
    create_native_error(heap, "TypeError", format!("Cannot set properties of {base} (setting '{key}')"))
}

#[cold]
#[inline(never)]
fn delete_error(heap: &mut Heap, key: &str) -> Value {
    create_native_error(heap, "TypeError", format!("Cannot delete property '{key}' of object"))
}

/// What a store to an array element or `length` throws: a bad length, or in strict code a refused write.
#[inline(never)]
fn array_store_error(heap: &mut Heap, id: usize, key: &str, value: &Value, strict: bool) -> Option<Value> {
    if let Some(thrown) = invalid_array_length(heap, key, value) {
        return Some(thrown);
    }
    if strict && key == "length" {
        let requested = match value {
            Value::Int(length) if *length >= 0 => Some(*length as usize),
            Value::Number(length) if length.fract() == 0.0 && *length >= 0.0 && *length <= u32::MAX as f64 => Some(*length as usize),
            _ => None,
        };
        if requested.is_some_and(|requested| heap.array_truncation_blocked(id, requested)) {
            heap.set_array_prop(id, key, value.clone());
            return Some(create_native_error(heap, "TypeError", "Cannot delete property of array while setting length".to_string()));
        }
    }
    (strict && heap.array_write_refused(id, key)).then(|| create_native_error(heap, "TypeError", format!("Cannot assign to read only property '{key}' of object")))
}

/// The record's reading of a global: its value, or what to throw; `None` when it has no such binding.
#[inline(never)]
fn lexical_global(heap: &Heap, name: &JsStr) -> Option<Result<Value, String>> {
    use crate::runtime::heap::global_lex::Lex;
    match heap.lex_lookup(name) {
        Lex::Absent => None,
        Lex::Bound { value, .. } => Some(Ok(value)),
        Lex::Uninit => Some(Err(format!("Cannot access '{name}' before initialization"))),
    }
}

/// `GlobalTarget` and `InitGlobal` on the operand stack.
#[inline(never)]
fn global_binding_op(heap: &mut Heap, name: &JsStr, mode: u8, stack: &mut Vec<Value>) -> Result<(), (&'static str, String)> {
    if mode == u8::MAX {
        if let Some(value) = stack.pop() {
            heap.initialize_lexical(name, value);
        }
        return Ok(());
    }
    stack.push(heap.global_target(name, mode)?);
    Ok(())
}

fn create_native_error(heap: &mut Heap, constructor_name: &str, message: String) -> Value {
    let prototype = match heap.intrinsic(constructor_name) {
        Value::Object(ctor) => match heap.get_prop(ctor, "prototype") {
            Value::Object(proto) => Some(proto),
            _ => None,
        },
        _ => None,
    };
    let object_id = heap.alloc_object_with_prototype(prototype);
    heap.record_error_object(object_id);
    heap.set_prop(
        object_id,
        "name",
        Value::String(JsStr::from(constructor_name.to_string())),
    );
    heap.set_prop(object_id, "message", Value::String(JsStr::from(message)));
    let constructor = heap.intrinsic(constructor_name);
    heap.set_prop(object_id, "constructor", constructor);
    Value::Object(object_id)
}

fn split_native_error_string(text: &str) -> Option<(&'static str, String)> {
    const ERROR_NAMES: [&str; 6] = [
        "TypeError",
        "ReferenceError",
        "RangeError",
        "SyntaxError",
        "URIError",
        "EvalError",
    ];
    for name in ERROR_NAMES {
        if text == name {
            return Some((name, String::new()));
        }
        if let Some(rest) = text.strip_prefix(name)
            && let Some(rest) = rest.strip_prefix(':')
        {
            return Some((name, rest.trim_start().to_string()));
        }
    }
    None
}

fn normalize_builtin_throw_value(heap: &mut Heap, thrown: Value) -> Value {
    match thrown {
        Value::String(text) => {
            if let Some((error_name, message)) = split_native_error_string(&text) {
                create_native_error(heap, error_name, message)
            } else {
                Value::String(text)
            }
        }
        other => other,
    }
}

/// A function value of `callee` made in the frame at `stack_base`, which runs
/// `outer`: the variables it captures move to cells both share.
pub(super) fn make_closure(
    stack: &mut [Value],
    heap: &mut Heap,
    outer: &BytecodeChunk,
    callee: Rc<BytecodeChunk>,
    stack_base: usize,
    num_locals: usize,
) -> Value {
    let made = callee.later.as_ref().and_then(|later| later.made.get()).cloned();
    let callee = made.unwrap_or(callee);
    if callee.captured_names.is_empty() {
        return Value::DynamicFunction(heap.alloc_shared_dynamic_function(callee));
    }
    let slots = callee.capture_slots(outer);
    let captures = Captures::of(slots.len(), |index| {
        let local = slots[index]
            .0
            .map(|slot| slot as usize)
            .filter(|slot| *slot < num_locals)
            .and_then(|slot| stack.get_mut(stack_base + slot));
        let cell = match local {
            Some(local) => heap.share_local(local),
            None => heap.alloc_cell(Value::Undefined),
        };
        cell as u32
    });
    Value::DynamicFunction(heap.alloc_closure(callee, captures))
}

/// Whether an environment variable asked for per-instruction diagnostics.
fn instructions_watched() -> bool {
    static WATCHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WATCHED.get_or_init(|| {
        crate::vm::profile::enabled() || std::env::var_os("LIORA_HEAP_STATS").is_some()
    })
}

fn interpret_program_with_trace_and_limit(
    program: &Program,
    trace: bool,
    step_limit: Option<u64>,
    cancel: Option<&AtomicBool>,
    test262_mode: bool,
    compat_mode: bool,
    enable_jit: bool,
    enable_infinite_loop_detection: bool,
) -> (Result<Completion, VmError>, Heap, Option<JitTieringStats>) {
    let mut heap = Heap::new();
    crate::realm::install_self_hosted(&mut heap);
    heap.remaining_steps = step_limit;
    if test262_mode {
        heap.init_test262_globals();
        // A runaway test fails instead of exhausting the machine.
        heap.max_bytes = Some(TEST262_MAX_BYTES);
    }
    if compat_mode {
        heap.init_compat_globals();
    }
    let global_id = heap.global_object();
    for (name, chunk_idx) in &program.global_funcs {
        if *chunk_idx < program.chunks.len() {
            heap.set_prop(global_id, name, Value::Function(*chunk_idx));
        }
    }
    let mut jit_stats = if enable_jit {
        Some(JitTieringStats::default())
    } else {
        None
    };
    let result = interpret_program_with_heap(
        program,
        &mut heap,
        trace,
        cancel,
        enable_jit,
        enable_infinite_loop_detection,
        jit_stats.as_mut(),
    );
    (result, heap, jit_stats)
}

pub fn interpret_program_with_heap(
    program: &Program,
    heap: &mut Heap,
    trace: bool,
    cancel: Option<&AtomicBool>,
    enable_jit: bool,
    enable_infinite_loop_detection: bool,
    jit_stats: Option<&mut JitTieringStats>,
) -> Result<Completion, VmError> {
    if let Some(code) = &program.nested {
        if let Some(init) = &code.init {
            run_entry(program, heap, program.entry, Some(init), trace, cancel, enable_jit, enable_infinite_loop_detection, None)?;
        }
        return run_entry(program, heap, program.entry, Some(&code.entry), trace, cancel, enable_jit, enable_infinite_loop_detection, jit_stats);
    }
    if let Some(init_idx) = program.init_entry {
        interpret_program_with_heap_and_entry(
            program,
            heap,
            init_idx,
            trace,
            cancel,
            enable_jit,
            enable_infinite_loop_detection,
            None,
        )?;
    }
    interpret_program_with_heap_and_entry(
        program,
        heap,
        program.entry,
        trace,
        cancel,
        enable_jit,
        enable_infinite_loop_detection,
        jit_stats,
    )
}

/// Throttle (cancel/cycle check) runs every CHECK_INTERVAL steps.
/// Cycle detection catches infinite loops; cancel supports wall-clock timeout.
const CHECK_INTERVAL: u32 = 1024;
const CYCLE_THRESHOLD: usize = 3;
const MAX_CYCLE_PERIOD: usize = 4;

#[inline(always)]
fn has_repeating_cycle_hashes(hashes: &VecDeque<u64>) -> bool {
    for cycle_period in 1..=MAX_CYCLE_PERIOD {
        let required_samples = cycle_period * (CYCLE_THRESHOLD + 1);
        if hashes.len() < required_samples {
            continue;
        }
        let window_start = hashes.len() - required_samples;
        let mut is_cycle = true;
        for sample_offset in cycle_period..required_samples {
            let current_hash = hashes[window_start + sample_offset];
            let previous_hash = hashes[window_start + sample_offset - cycle_period];
            if current_hash != previous_hash {
                is_cycle = false;
                break;
            }
        }
        if is_cycle {
            return true;
        }
    }
    false
}

#[inline(always)]
fn value_fingerprint(value: &Value) -> u64 {
    match value {
        Value::Undefined | Value::Uninit => 0,
        Value::Null => 1,
        Value::Bool(b) => 2 + u64::from(*b),
        Value::Int(n) => (*n as i64 as u64).wrapping_mul(0x9E37_79B1),
        Value::Number(n) => n.to_bits(),
        Value::BigInt(s) => {
            let mut h = (s.len() as u64).wrapping_mul(131);
            if let Some(first) = s.as_bytes().first() {
                h = h.wrapping_mul(257).wrapping_add(*first as u64);
            }
            if let Some(last) = s.as_bytes().last() {
                h = h.wrapping_mul(257).wrapping_add(*last as u64);
            }
            h
        }
        Value::String(s) => {
            let mut h = (s.len() as u64).wrapping_mul(131).wrapping_add(17);
            if let Some(first) = s.as_bytes().first() {
                h = h.wrapping_mul(257).wrapping_add(*first as u64);
            }
            if let Some(last) = s.as_bytes().last() {
                h = h.wrapping_mul(257).wrapping_add(*last as u64);
            }
            h
        }
        Value::Symbol(id) => 0x1000_0000_0000_0000 | (*id as u64),
        Value::Object(id) => 0x2000_0000_0000_0000 | (*id as u64),
        Value::Array(id) => 0x3000_0000_0000_0000 | (*id as u64),
        Value::Map(id) => 0x4000_0000_0000_0000 | (*id as u64),
        Value::Set(id) => 0x5000_0000_0000_0000 | (*id as u64),
        Value::Date(id) => 0x6000_0000_0000_0000 | (*id as u64),
        Value::Function(id) => 0x7000_0000_0000_0000 | (*id as u64),
        Value::DynamicFunction(id) => 0x7100_0000_0000_0000 | (*id as u64),
        Value::Builtin(id) => 0x7200_0000_0000_0000 | (*id as u64),
        Value::BoundBuiltin(append_target, id, _) => {
            0x7300_0000_0000_0000 | (*id as u64) | (u64::from(*append_target) << 8)
        }
        Value::BoundFunction(bound) => 0x7400_0000_0000_0000 | (bound.object as u64),
        Value::Generator(id) => 0x8000_0000_0000_0000 | (*id as u64),
        Value::Promise(id) | Value::Cell(id) => 0x9000_0000_0000_0000 | (*id as u64),
    }
}

#[inline(always)]
fn hash_execution_state(
    chunk_index: usize,
    pc: usize,
    stack_len: usize,
    frames_len: usize,
    stack: &[Value],
    stack_base: usize,
    num_locals: usize,
    heap: &Heap,
) -> u64 {
    let mut hash = (chunk_index as u64)
        .wrapping_mul(31)
        .wrapping_add(pc as u64)
        .wrapping_mul(31)
        .wrapping_add(stack_len as u64)
        .wrapping_mul(31)
        .wrapping_add(frames_len as u64);

    const LOCAL_SAMPLE_SIZE: usize = 16;
    if num_locals <= LOCAL_SAMPLE_SIZE * 2 {
        for local_offset in 0..num_locals {
            let local_index = stack_base + local_offset;
            if let Some(local_value) = stack.get(local_index) {
                hash = hash
                    .wrapping_mul(131)
                    .wrapping_add(value_fingerprint(heap.local(local_value)));
            }
        }
    } else {
        for local_offset in 0..LOCAL_SAMPLE_SIZE {
            let local_index = stack_base + local_offset;
            if let Some(local_value) = stack.get(local_index) {
                hash = hash
                    .wrapping_mul(131)
                    .wrapping_add(value_fingerprint(heap.local(local_value)));
            }
        }
        let tail_start = num_locals.saturating_sub(LOCAL_SAMPLE_SIZE);
        for local_offset in tail_start..num_locals {
            let local_index = stack_base + local_offset;
            if let Some(local_value) = stack.get(local_index) {
                hash = hash
                    .wrapping_mul(131)
                    .wrapping_add(value_fingerprint(heap.local(local_value)));
            }
        }
    }

    let operand_start = stack_base.saturating_add(num_locals);
    if operand_start <= stack_len {
        for operand_value in stack[operand_start..].iter().rev().take(8) {
            hash = hash
                .wrapping_mul(131)
                .wrapping_add(value_fingerprint(operand_value));
        }
    }

    hash
}

#[inline(always)]
fn apply_relative_jump(pc: usize, offset: i16, code_len: usize) -> Result<usize, VmError> {
    let target = pc
        .checked_add_signed(offset as isize)
        .ok_or(VmError::InvalidJumpTarget { pc, offset })?;
    if target > code_len {
        return Err(VmError::InvalidJumpTarget { pc, offset });
    }
    Ok(target)
}

pub fn interpret_program_with_heap_and_entry(
    program: &Program,
    heap: &mut Heap,
    entry: usize,
    trace: bool,
    cancel: Option<&AtomicBool>,
    enable_jit: bool,
    enable_infinite_loop_detection: bool,
    jit_report: Option<&mut JitTieringStats>,
) -> Result<Completion, VmError> {
    run_entry(program, heap, entry, None, trace, cancel, enable_jit, enable_infinite_loop_detection, jit_report)
}

/// `execute_builtin` for a builtin that may start a nested run (`eval`): what this run holds,
/// and what its caller `waiting` links hold, is listed for that run's collections.
fn execute_builtin_in(
    state: &mut RunState,
    waiting: &[Link],
    ctx: &mut builtins::BuiltinContext,
    builtin_id: u32,
    argc: usize,
) -> Result<BuiltinResult, VmError> {
    let nests = builtins::traits(builtin_id) & builtins::NESTS != 0;
    if nests {
        let mut outer = crate::runtime::heap::OuterRoots::default();
        if let Some(mut values) = state.values()
            && waiting.iter().all(|link| link.held(&mut values))
        {
            outer.known = true;
            state.native_chains.walks(&mut outer.walks);
            outer.values = values;
        }
        ctx.heap.outer_roots.push(outer);
    }
    let result = execute_builtin(builtin_id, argc, &mut state.stack, ctx);
    if nests {
        ctx.heap.outer_roots.pop();
    }
    result
}

/// Whether a running script should stop for a collection.
fn wants_collection(heap: &Heap) -> bool {
    static STRESS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    heap.wants_collection() || heap.nears_limit() || heap.grew_a_little() && *STRESS.get_or_init(|| std::env::var_os("LIORA_GC_STRESS").is_some())
}

/// Runs function `entry` of `program`, or `nested` when it is given.
#[allow(clippy::too_many_arguments)]
fn run_entry(
    program: &Program,
    heap: &mut Heap,
    entry: usize,
    nested: Option<&Rc<BytecodeChunk>>,
    trace: bool,
    cancel: Option<&AtomicBool>,
    enable_jit: bool,
    enable_infinite_loop_detection: bool,
    jit_report: Option<&mut JitTieringStats>,
) -> Result<Completion, VmError> {
    heap.run_depth += 1;
    let realm = heap.realm.number;
    let result = run_frames(program, heap, entry, nested, trace, cancel, enable_jit, enable_infinite_loop_detection, jit_report);
    heap.enter_realm(realm);
    heap.run_depth -= 1;
    result
}

#[allow(clippy::too_many_arguments)]
/// How a run of compiled code ended.
enum NativeRun {
    /// There was none to run.
    Idle,
    /// The interpreter has the next instruction.
    Stopped,
    /// The main loop goes on from where the top frame is.
    Moved,
    /// A builtin the top frame calls gave no value, and its operands are gone.
    Asked(builtins::BuiltinError),
}

/// Does what a builtin called at `call_pc` ended with: its value goes to the operands, now or when
/// what it wants called returns.
fn settle_builtin(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    call_pc: usize,
    result: BuiltinResult,
) -> Result<Option<Completion>, VmError> {
    match result {
        BuiltinResult::Push(value) => state.stack.push(value),
        BuiltinResult::Throw(thrown) => {
            let thrown = normalize_builtin_throw_value(heap, thrown);
            return propagate_call_throw(program, heap, state, chunk, call_pc, thrown);
        }
        BuiltinResult::Invoke { callee, this_arg, args, new_object } => {
            return handle_apply_invoke(program, heap, state, chunk, call_pc, callee, this_arg, args, new_object);
        }
        BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing } => {
            if resume_generator(heap, state, gen_id, sent_value, throwing).is_err() {
                state.stack.push(Value::Undefined);
            }
        }
    }
    Ok(None)
}

/// What a builtin's call of a script function came to.
enum Compiled {
    Value(Value),
    /// The function goes on in frames, of which this is the first.
    Entered { frame: usize },
    Refused(Vec<Value>),
}

/// Calls inside compiled code that wait for each other before they become frames.
const MOST_NESTED: usize = 64;
/// Room for the locals and operands of those calls.
const NESTED_ROOM: usize = 2_048;

/// Runs compiled code from the top frame's place, through its calls and returns, for as long as
/// the frame on top has any.
#[inline(always)]
fn run_native(program: &Program, heap: &mut Heap, state: &mut RunState, fuel: &mut i64) -> NativeRun {
    let mut end = NativeRun::Idle;
    loop {
        let Some(frame) = state.frames.last_mut() else { return end };
        let chunk: &BytecodeChunk = if frame.is_dynamic {
            match state.chunks_stack.get(frame.chunk_index) {
                Some(chunk) => chunk,
                None => return end,
            }
        } else {
            match program.chunks.get(frame.chunk_index) {
                Some(chunk) => chunk,
                None => return end,
            }
        };
        if frame.pc == 0 {
            chunk.native.warm();
        }
        if chunk.native.is_due() || chunk.native.is_wrong() {
            let locals = state.stack.get(frame.stack_base..frame.stack_base + chunk.num_locals as usize);
            chunk.native.compile(chunk, program, heap, locals.unwrap_or_default());
        }
        let Some(code) = chunk.native.code() else { return end };
        let Some(depth) = code.depth_at(frame.pc) else { return end };
        let (base, pc, floor) = (frame.stack_base, frame.pc, frame.stack_base + frame.num_locals);
        if state.stack.len() != floor + depth || frame.num_locals != chunk.num_locals as usize {
            return end;
        }
        state.stack.reserve(code.max_depth + NESTED_ROOM);
        if !chunk.is_strict && matches!(frame.this_value, Value::Undefined | Value::Null) {
            // What sloppy code reads as its `this`.
            frame.this_value = Value::Object(heap.global_object());
        }
        // A `new.target` that waits goes to the next call, which must see it.
        let nests = state.tiering.is_off() && state.pending_new_target.is_none() && !heap.has_realms();
        let mut context = super::native::Context {
            heap,
            fuel: *fuel,
            this: &frame.this_value,
            new_target: &frame.new_target,
            returning: i64::from(state.resume_return),
            constructs: 0,
            within_generator: false,
            cells: heap.capture_cells.as_ptr(),
            objects: heap.objects_place(),
            arrays: heap.arrays_place(),
            program,
            asked: None,
            levels: if nests { MOST_NESTED.min(MAX_CALL_DEPTH.saturating_sub(state.frames.len())) as i64 } else { 0 },
            // SAFETY: the end of the vector's room.
            end: unsafe { state.stack.as_ptr().add(state.stack.capacity()) },
            stopped: Vec::new(),
        };
        // SAFETY: the frame's locals are at `base` and `depth` operands above them, with room for
        // more; the vector lets go of the operands until the code says how many there are.
        let (mut stop, mut pc) = unsafe {
            state.stack.set_len(floor);
            let locals = state.stack.as_mut_ptr().add(base);
            let (stop, pc, depth) = code.run(&mut context, locals, pc);
            state.stack.set_len(floor + depth);
            (stop, pc)
        };
        state.resume_return = context.returning != 0;
        *fuel = context.fuel;
        let (stopped, asked) = (context.stopped, context.asked);
        let mut chunk: *const BytecodeChunk = chunk;
        for call in stopped.into_iter().rev() {
            state.frames.last_mut().expect("the code ran in a frame").pc = pc;
            (stop, pc, chunk) = (call.stop, call.pc, call.chunk);
            state.add_frame(heap, call);
        }
        // SAFETY: the program, or the frame on top through `chunks_stack`, keeps the chunk.
        let chunk = unsafe { &*chunk };
        let op = chunk.code.get(pc).copied();
        let count = if stop == super::native::Stop::Call { chunk.code[pc + 1] as usize } else { 0 };
        let at = state.frames.len() - 1;
        state.frames[at].pc = pc;
        end = NativeRun::Moved;
        if let Some(asked) = asked {
            return NativeRun::Asked(state.take_asked(chunk, pc, asked));
        }
        // Another realm is entered and left by the main loop.
        if heap.has_realms() && matches!(stop, super::native::Stop::Call | super::native::Stop::Return) {
            return NativeRun::Stopped;
        }
        match stop {
            super::native::Stop::Interpret => return NativeRun::Stopped,
            super::native::Stop::Fuel => return end,
            super::native::Stop::Call => {
                let entered = match op {
                    Some(0x44) => state.enter_plain_construct(program, heap, count),
                    _ => state.enter_plain_call(program, heap, count),
                };
                if !entered {
                    return NativeRun::Stopped;
                }
                state.frames[at].pc = pc + 2;
                *fuel -= 1;
                if *fuel <= 0 || state.frames.len() > MAX_CALL_DEPTH {
                    return end;
                }
            }
            super::native::Stop::Return => {
                if chunk.derived_constructor || !state.leave_plain_call() {
                    return NativeRun::Stopped;
                }
            }
            super::native::Stop::Nested => unreachable!("the innermost call stopped for itself"),
        }
    }
}

fn run_frames(
    program: &Program,
    heap: &mut Heap,
    entry: usize,
    nested: Option<&Rc<BytecodeChunk>>,
    trace: bool,
    cancel: Option<&AtomicBool>,
    enable_jit: bool,
    enable_infinite_loop_detection: bool,
    jit_report: Option<&mut JitTieringStats>,
) -> Result<Completion, VmError> {
    let entry_chunk = match nested {
        Some(chunk) => chunk,
        None => program.chunks.get(entry).ok_or(VmError::InvalidConstIndex(entry))?,
    };
    let num_locals = entry_chunk.num_locals as usize;
    let mut stack = Vec::with_capacity(512);
    stack.extend(std::iter::repeat_n(Value::Undefined, num_locals));
    // Top-level entry functions (like `main`) may reference user-defined globals
    // (e.g. class declarations stored in globalThis by __init__) via capture slots
    // that are never filled by the normal DynamicFunction mechanism because the
    // driver invokes them directly by chunk index. Seed those slots from globalThis.
    for cap_name in &entry_chunk.captured_names {
        if let Some(slot) = entry_chunk.slot_named(cap_name) {
            let val = heap.get_global(cap_name);
            if !matches!(val, Value::Undefined) && (slot as usize) < num_locals {
                stack[slot as usize] = val;
            }
        }
    }
    if nested.is_none() {
        // A realm's table only grows; a different program's is taken over whole.
        let (known, all) = (heap.static_function_lengths.len(), program.chunks.len());
        let same = known <= all && known.checked_sub(1).is_none_or(|last| program.chunks.length(last) == Some(heap.static_function_lengths[last]));
        let from = if same { known } else { 0 };
        heap.static_function_lengths.truncate(from);
        heap.static_function_lengths.extend((from..all).map(|i| program.chunks.length(i).unwrap_or(0)));
    }
    // An indirect eval runs its code with `this` as the global object, even when strict.
    let entry_this = if std::mem::take(&mut heap.indirect_eval_this) {
        Value::Object(heap.global_object())
    } else {
        Value::Undefined
    };
    let mut state = RunState {
        stack,
        frames: vec![Frame {
            id: 0,
            chunk_index: if nested.is_some() { 0 } else { entry },
            is_dynamic: nested.is_some(),
            pc: 0,
            stack_base: 0,
            num_locals,
            this_value: entry_this,
            rethrow_after_finally: false,
            new_object: None,
                    new_target: Value::Undefined,
            dynamic_function_id: None,
            generator_id: None,
            is_async: entry_chunk.is_async,
        }],
        chunks_stack: nested.cloned().into_iter().collect(),
        tiering: JitTiering::new(
            program.chunks.len(),
            enable_jit && !trace && cancel.is_none() && heap.remaining_steps.is_none() && heap.interrupt.is_none(),
        ),
        next_frame_id: 1,
        discard_returns: HashSet::default(),
        strict_traps: HashMap::default(),
        native_chains: Chains::default(),
        native: false,
        call_fuel: super::native::FUEL,
        asked: None,
        call_threw: false,
        pending_new_target: None,
        define_next: false,
        key_converted: None,
        intercept_throws: false,
        intercepted: None,
        pending_throw: None,
        resume_return: false,
        yield_raw: false,
        jit_report,
    };

    // Diagnostics that count every instruction, so none may run unseen.
    let watched = instructions_watched();
    let simple_loop = !trace && !watched;
    let native = simple_loop && !enable_infinite_loop_detection && super::native::allowed();
    state.native = native;
    let mut fuel = super::native::FUEL;
    // Compiled code left the next instruction to the interpreter.
    let mut stopped_here = false;
    let mut loop_counter: u32 = 0;
    let mut recent_cycle_hashes: VecDeque<u64> =
        VecDeque::with_capacity(MAX_CYCLE_PERIOD * (CYCLE_THRESHOLD + 1));
    // The frame that ran last, to keep captured variables in step when
    // control moves between frames.
    let mut active: Option<(usize, usize)> = state.frames.last().map(|f| (state.frames.len(), f.id));

    let first_realm = heap.realm.number;

    loop {
        if let Some(top) = state.frames.last() {
            if heap.has_realms() {
                heap.enter_realm(match top.dynamic_function_id {
                    Some(function) => heap.function_realm(&Value::DynamicFunction(function)),
                    None if top.is_dynamic => first_realm,
                    None => 0,
                });
            }
            let now = (state.frames.len(), top.id);
            if active != Some(now) {
                if now.0 > MAX_CALL_DEPTH {
                    // Unbounded recursion: a catchable RangeError, as engines throw.
                    let (index, dynamic, pc) = (top.chunk_index, top.is_dynamic, top.pc);
                    let chunk = resolve_active_chunk(program, &state, index, dynamic)?;
                    let thrown = create_native_error(heap, "RangeError", "Maximum call stack size exceeded".into());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, chunk.as_chunk(), pc, thrown)? {
                        return Ok(completion);
                    }
                    active = None;
                    continue;
                }
                active = Some(now);
            }
            if let Some(error) = state.asked.take() {
                // The frame that called may be one that compiled code entered.
                let at = state.frames.len() - 1;
                let call_pc = state.frames[at].pc;
                let (index, dynamic) = (state.frames[at].chunk_index, state.frames[at].is_dynamic);
                let caller = resolve_active_chunk(program, &state, index, dynamic)?;
                let next = call_pc + if caller.as_chunk().code[call_pc] == 0x42 { 2 } else { usize::from(caller.as_chunk().code[call_pc] == 0x45) + 3 };
                if let Some(completion) = settle_builtin(program, heap, &mut state, caller.as_chunk(), call_pc, error.into())? {
                    return Ok(completion);
                }
                // Unless a handler took over.
                if at < state.frames.len() && state.frames[at].pc == call_pc {
                    state.frames[at].pc = next;
                }
                continue;
            }
            if let Some(thrown) = state.pending_throw.take() {
                let top = state.frames.last().ok_or(VmError::StackUnderflow { chunk_index: 0, pc: 0, opcode: 0, stack_len: 0 })?;
                let (index, dynamic, pc) = (top.chunk_index, top.is_dynamic, top.pc);
                let chunk = resolve_active_chunk(program, &state, index, dynamic)?;
                if let Some(completion) =
                    propagate_call_throw(program, heap, &mut state, chunk.as_chunk(), pc.saturating_sub(1), thrown)?
                {
                    return Ok(completion);
                }
                active = None;
                continue;
            }
        }
        if let Some(remaining) = &mut heap.remaining_steps {
            if *remaining == 0 {
                return Err(VmError::StepLimitExceeded);
            }
            *remaining -= 1;
        }
        let frames_len = state.frames.len();
        let stack_len = state.stack.len();
        let frame_idx = state.frames.len().saturating_sub(1);
        let (chunk_index, is_dynamic, stack_base, num_locals, frame_pc) = {
            let f = state.frames.get(frame_idx).ok_or(VmError::StackUnderflow {
                chunk_index: 0,
                pc: 0,
                opcode: 0,
                stack_len: 0,
            })?;
            (
                f.chunk_index,
                f.is_dynamic,
                f.stack_base,
                f.num_locals,
                f.pc,
            )
        };
        let mut frame_pc = frame_pc;
        let mut pc = frame_pc;

        if state.call_fuel <= 1 {
            state.call_fuel = super::native::FUEL;
            loop_counter |= CHECK_INTERVAL_MASK;
        }
        loop_counter = loop_counter.wrapping_add(1);
        if (loop_counter & CHECK_INTERVAL_MASK) == 0 {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed))
                || heap.interrupt.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed))
            {
                heap.last_interrupt = Some(match resolve_active_chunk(program, &state, chunk_index, is_dynamic) {
                    Ok(active) => execution_point(active.as_chunk(), pc, state.frames.len()),
                    Err(_) => ExecutionPoint {
                        line: 0,
                        column: 0,
                        depth: state.frames.len(),
                        function_head: String::new(),
                        snippet: String::new(),
                    },
                });
                return Err(VmError::Cancelled);
            }
            if heap.run_depth as usize == heap.outer_roots.len() + 1
                && wants_collection(heap)
                && heap.outer_roots.iter().all(|outer| outer.known)
                && let Some(mut values) = state.values()
            {
                for outer in &heap.outer_roots {
                    values.extend(outer.values.iter().cloned());
                }
                let mut walks = Vec::new();
                state.native_chains.walks(&mut walks);
                walks.extend(heap.outer_roots.iter().flat_map(|outer| outer.walks.iter().cloned()));
                heap.running = values;
                heap.walked = walks;
                crate::host::collect_via_host(heap);
                heap.running = Vec::new();
                heap.walked = Vec::new();
            }
            if heap.over_hard_limit() {
                // Past the limit and its slack: stop the run, not catchable.
                return Err(VmError::OutOfMemory);
            }
            if heap.take_oom_signal() {
                // Past the limit: one catchable RangeError for the script.
                let thrown = create_native_error(heap, "RangeError", "out of memory".to_string());
                let active = resolve_active_chunk(program, &state, chunk_index, is_dynamic)?;
                if let Some(completion) =
                    propagate_call_throw(program, heap, &mut state, active.as_chunk(), pc.saturating_sub(1), thrown)?
                {
                    return Ok(completion);
                }
                continue;
            }
            if enable_infinite_loop_detection {
                let h = hash_execution_state(
                    chunk_index,
                    pc,
                    stack_len,
                    frames_len,
                    &state.stack,
                    stack_base,
                    num_locals,
                    heap,
                );
                recent_cycle_hashes.push_back(h);
                let max_samples = MAX_CYCLE_PERIOD * (CYCLE_THRESHOLD + 1);
                while recent_cycle_hashes.len() > max_samples {
                    recent_cycle_hashes.pop_front();
                }
                if has_repeating_cycle_hashes(&recent_cycle_hashes) {
                    return Err(VmError::InfiniteLoopDetected);
                }
            }
        }
        let active_chunk = resolve_active_chunk(program, &state, chunk_index, is_dynamic)?;
        let chunk = active_chunk.as_chunk();
        let code = &chunk.code;
        let constants = &chunk.constants;

        // The run of simple instructions here, up to the next interrupt check.
        if simple_loop && heap.remaining_steps.is_none() && (state.key_converted.is_none() || state.key_converted != Some((state.frames.len(), pc))) {
            if native && !std::mem::take(&mut stopped_here) && !state.define_next {
                match run_native(program, heap, &mut state, &mut fuel) {
                    NativeRun::Idle => {}
                    NativeRun::Stopped => {
                        stopped_here = true;
                        continue;
                    }
                    NativeRun::Asked(error) => {
                        state.asked = Some(error);
                        continue;
                    }
                    NativeRun::Moved => {
                        if fuel <= 0 {
                            // The next turn looks at interrupts and the heap.
                            fuel = super::native::FUEL;
                            loop_counter |= CHECK_INTERVAL_MASK;
                        }
                        continue;
                    }
                }
            }
            let budget = CHECK_INTERVAL_MASK - (loop_counter & CHECK_INTERVAL_MASK);
            let (stop, ran) = super::simple_ops::run(
                &mut state.stack,
                heap,
                chunk,
                &state.frames[frame_idx].this_value,
                !state.define_next,
                stack_base,
                num_locals,
                pc,
                budget,
            );
            if ran > 0 {
                loop_counter = loop_counter.wrapping_add(ran);
                pc = stop;
                frame_pc = stop;
                state.frames[frame_idx].pc = stop;
                if ran == budget || (native && (chunk.native.is_due() || chunk.native.takes_over(stop))) {
                    continue;
                }
            }
        }

        if pc >= code.len() {
            break;
        }

        let trace_pc = pc;
        let op = code[pc];
        pc += 1;

        if trace {
            trace_op(trace_pc, op);
        }
        if watched {
            heap_stats_tick(program, heap, &state);
            crate::vm::profile::sample(|| profile_describe(heap, chunk, trace_pc));
            crate::vm::profile::note_chunk(chunk as *const BytecodeChunk as usize, || profile_describe(heap, chunk, trace_pc));
            crate::vm::profile::count_opcode(op);
        }

        let stack_len_at_op = state.stack.len();
        let underflow_chunk = chunk_index;
        let underflow = move || VmError::StackUnderflow {
            chunk_index: underflow_chunk,
            pc: trace_pc,
            opcode: op,
            stack_len: stack_len_at_op,
        };
        // A sum too long to be a text is a catchable error.
        macro_rules! refuse_long_text {
            () => {
                if let Some(message) = crate::runtime::js_str::take_refusal() {
                    state.stack.pop();
                    let thrown = create_native_error(heap, "RangeError", message.to_string());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
            };
        }
        match op {
            // ---- Stack / Locals ----
            0x01 => {
                let idx = read_u8(code, pc) as usize;
                pc += 1;
                let val = match constants.get(idx).ok_or(VmError::InvalidConstIndex(idx))? {
                    ConstEntry::Global(name) => heap.read_global(name),
                    ConstEntry::Code(code) => make_closure(&mut state.stack, heap, chunk, Rc::clone(code), stack_base, num_locals),
                    ConstEntry::Function(func_idx) | ConstEntry::DynamicFunction(func_idx) => {
                        let dynamic =
                            matches!(constants.get(idx), Some(ConstEntry::DynamicFunction(_)));
                        let callee = if dynamic {
                            heap.dynamic_chunks.get(*func_idx).cloned()
                        } else {
                            program.chunks.get(*func_idx).map(|_| program.shared_chunk(*func_idx))
                        }
                        .ok_or(VmError::InvalidConstIndex(*func_idx))?;
                        make_closure(&mut state.stack, heap, chunk, callee, stack_base, num_locals)
                    }
                    c => c.to_value(),
                };
                state.stack.push(val);
            }
            0x0F | 0x47 => {
                let idx = if op == 0x47 {
                    let v = read_u32(code, pc) as usize;
                    pc += 4;
                    v
                } else {
                    let v = read_u16(code, pc) as usize;
                    pc += 2;
                    v
                };
                let val = match constants.get(idx).ok_or(VmError::InvalidConstIndex(idx))? {
                    ConstEntry::Global(name) => heap.read_global(name),
                    ConstEntry::Code(code) => make_closure(&mut state.stack, heap, chunk, Rc::clone(code), stack_base, num_locals),
                    ConstEntry::Function(func_idx) | ConstEntry::DynamicFunction(func_idx) => {
                        let dynamic =
                            matches!(constants.get(idx), Some(ConstEntry::DynamicFunction(_)));
                        let callee = if dynamic {
                            heap.dynamic_chunks.get(*func_idx).cloned()
                        } else {
                            program.chunks.get(*func_idx).map(|_| program.shared_chunk(*func_idx))
                        }
                        .ok_or(VmError::InvalidConstIndex(*func_idx))?;
                        make_closure(&mut state.stack, heap, chunk, callee, stack_base, num_locals)
                    }
                    c => c.to_value(),
                };
                state.stack.push(val);
            }
            0x02 => {
                state.stack.pop().ok_or_else(underflow)?;
            }
            0x03 => {
                let slot = read_u8(code, pc) as usize;
                pc += 1;
                let val = if slot < num_locals {
                    state
                        .stack
                        .get(stack_base + slot)
                        .map(|local| heap.local(local).clone())
                        .unwrap_or(Value::Undefined)
                } else {
                    Value::Undefined
                };
                crate::vm::profile::copy_string(&val);
                state.stack.push(val);
            }
            0x08 => {
                let slot = read_u16(code, pc) as usize;
                pc += 2;
                let val = if slot < num_locals {
                    state
                        .stack
                        .get(stack_base + slot)
                        .map(|local| heap.local(local).clone())
                        .unwrap_or(Value::Undefined)
                } else {
                    Value::Undefined
                };
                state.stack.push(val);
            }
            0x04 => {
                let slot = read_u8(code, pc) as usize;
                pc += 1;
                let val = state.stack.pop().ok_or_else(underflow)?;
                if slot < num_locals
                    && let Some(ptr) = state.stack.get_mut(stack_base + slot)
                {
                    heap.assign_local(ptr, val.clone());
                    sync_mapped_arguments_from_local(
                        &mut state, &chunk, stack_base, num_locals, slot, &val, heap,
                    );
                }
            }
            0x09 => {
                let slot = read_u16(code, pc) as usize;
                pc += 2;
                let val = state.stack.pop().ok_or_else(underflow)?;
                if slot < num_locals
                    && let Some(ptr) = state.stack.get_mut(stack_base + slot)
                {
                    heap.assign_local(ptr, val.clone());
                    sync_mapped_arguments_from_local(
                        &mut state, &chunk, stack_base, num_locals, slot, &val, heap,
                    );
                }
            }
            0x05 => {
                // Sloppy code sees the global object for an undefined or null `this`.
                let this = match &state.frames[frame_idx].this_value {
                    Value::Undefined | Value::Null if !chunk.is_strict => Value::Object(heap.global_object()),
                    primitive @ (Value::String(_)
                    | Value::Number(_)
                    | Value::Int(_)
                    | Value::Bool(_)
                    | Value::Symbol(_)
                    | Value::BigInt(_))
                        if !chunk.is_strict =>
                    {
                        // Sloppy code sees a wrapper object; keep it in the frame so identity is stable.
                        let boxed = Value::Object(heap.wrap_primitive(primitive.clone()));
                        state.frames[frame_idx].this_value = boxed.clone();
                        boxed
                    }
                    other => other.clone(),
                };
                state.stack.push(this);
            }
            0x06 => {
                let top = state.stack.last().cloned().ok_or_else(underflow)?;
                state.stack.push(top);
            }
            0x07 => {
                let len = state.stack.len();
                if len < 2 {
                    return Err(underflow());
                }
                state.stack.swap(len - 1, len - 2);
            }

            // ---- Arithmetic ----
            0x10 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                if needs_to_primitive(&lhs, heap) || needs_to_primitive(&rhs, heap) {
                    // `+` converts objects with `ToPrimitive`, which may run script.
                    let step = to_primitive_with(lhs, Hint::Default, heap, vec![rhs], |held, left, heap| {
                        let rhs = held.into_iter().next().unwrap_or(Value::Undefined);
                        to_primitive_with(rhs, Hint::Default, heap, vec![left], |held, right, heap| {
                            operate(0x10, &held[0], &right, heap, add_values)
                        })
                    });
                    if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                        return Ok(completion);
                    }
                } else {
                    let sum = match (&lhs, &rhs) {
                        (Value::Int(a), Value::Int(b)) => int_add(*a, *b),
                        (Value::Number(a), Value::Number(b)) => Value::Number(a + b),
                        _ => {
                            if let Some(message) = operand_error(op, &lhs, &rhs) {
                                let thrown = create_native_error(heap, "TypeError", message.to_string());
                                if let Some(completion) = propagate_call_throw(program, heap, &mut state, chunk, trace_pc, thrown)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            add_values(&lhs, &rhs)
                        }
                    };
                    state.stack.push(sum);
                    refuse_long_text!();
                }
            }
            0x6c => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                if matches!(rhs, Value::Symbol(_)) {
                    let thrown = create_native_error(heap, "TypeError", "Cannot convert a Symbol value to a string".to_string());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                } else if needs_to_primitive(&rhs, heap) {
                    let step = to_primitive_with(rhs, Hint::String, heap, vec![lhs], |held, right, _| NativeStep::Done(add_values(&held[0], &right)));
                    if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                        return Ok(completion);
                    }
                } else {
                    state.stack.push(add_values(&lhs, &rhs));
                    refuse_long_text!();
                }
            }
            0x69..=0x6b | 0x6d | 0x6e => {
                let value = state.stack.pop().ok_or_else(underflow)?;
                match value {
                    Value::Int(n) => state.stack.push(match op {
                        0x69 | 0x6e => value,
                        0x6a => int_add(n, 1),
                        0x6d if n == 0 => Value::Number(-0.0),
                        0x6d => int_sub(0, n),
                        _ => int_sub(n, 1),
                    }),
                    value if needs_to_primitive(&value, heap) => {
                        let step = to_primitive_with(value, Hint::Number, heap, vec![Value::Int(i32::from(op))], |held, primitive, heap| {
                            let op = held.first().map_or(0, |op| op.to_i32() as u8);
                            operate(op, &primitive, &primitive, heap, |value, _| update_value(op, value))
                        });
                        if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                            return Ok(completion);
                        }
                    }
                    value => {
                        if let Some(message) = operand_error(op, &value, &value) {
                            let thrown = create_native_error(heap, "TypeError", message.to_string());
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        state.stack.push(update_value(op, &value));
                    }
                }
            }
            0x27 if state.stack.last().is_some_and(|value| needs_to_primitive(value, heap)) => {
                let value = state.stack.pop().ok_or_else(underflow)?;
                let step = to_primitive_with(value, Hint::Number, heap, Vec::new(), |_, primitive, _| NativeStep::Done(bitwise_not(&primitive)));
                if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                    return Ok(completion);
                }
            }
            // Numeric and relational operators on objects: both operands
            // go through `ToPrimitive` (number hint, left first), which may
            // run script, and the operator applies to the primitives.
            0x11 | 0x12 | 0x13 | 0x14 | 0x15 | 0x16 | 0x19 | 0x1a | 0x1b | 0x1e | 0x1f | 0x23 | 0x24 | 0x25 | 0x26
                if state.stack.len() >= 2 && {
                    let (l, r) = (&state.stack[state.stack.len() - 2], &state.stack[state.stack.len() - 1]);
                    !matches!((l, r), (Value::Int(_) | Value::Number(_), Value::Int(_) | Value::Number(_)))
                        && (needs_to_primitive(r, heap) || needs_to_primitive(l, heap) || operand_error(op, l, r).is_some())
                } =>
            {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                let step = to_primitive_with(lhs, Hint::Number, heap, vec![rhs, Value::Int(i32::from(op))], |held, left, heap| {
                    let [rhs, op] = <[Value; 2]>::try_from(held).unwrap_or_else(|_| unreachable!("an operator holds two values"));
                    if matches!(left, Value::Symbol(_)) && !matches!(op.to_i32(), 0x14 | 0x19..=0x1b) {
                        return NativeStep::Throw(create_native_error(heap, "TypeError", "Cannot convert a Symbol value to a number".to_string()));
                    }
                    to_primitive_with(rhs, Hint::Number, heap, vec![left, op], |held, right, heap| {
                        let op = held[1].to_i32() as u8;
                        operate(op, &held[0], &right, heap, |left, right| primitive_binary(op, left, right))
                    })
                });
                if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                    return Ok(completion);
                }
            }
            // `==` / `!=` between an object and a primitive compares the
            // object's primitive value.
            0x2a | 0x2b
                if state.stack.len() >= 2 && {
                    let (l, r) = (&state.stack[state.stack.len() - 2], &state.stack[state.stack.len() - 1]);
                    let primitive = |v: &Value| !builtins::native_call::is_object(v) && !matches!(v, Value::Undefined | Value::Null);
                    (needs_to_primitive(l, heap) && primitive(r)) || (needs_to_primitive(r, heap) && primitive(l))
                } =>
            {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                let negate = op == 0x2b;
                let step = to_primitive_with(lhs, Hint::Default, heap, vec![rhs, Value::Bool(negate)], |held, left, heap| {
                    let [rhs, negate] = <[Value; 2]>::try_from(held).unwrap_or_else(|_| unreachable!("an operator holds two values"));
                    to_primitive_with(rhs, Hint::Default, heap, vec![left, negate], |held, right, _| {
                        NativeStep::Done(Value::Bool(loose_eq(&held[0], &right) != (held[1] == Value::Bool(true))))
                    })
                });
                if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                    return Ok(completion);
                }
            }
            0x11 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => int_sub(*a, *b),
                    _ => sub_values(&lhs, &rhs),
                });
            }
            0x12 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => int_mul(*a, *b),
                    _ => mul_values(&lhs, &rhs),
                });
            }
            0x13 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                if let Some(message) = bigint_range_error(0x13, &lhs, &rhs) {
                    let thrown = create_native_error(heap, "RangeError", message.to_string());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                state.stack.push(div_values(&lhs, &rhs));
            }
            0x14 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => Value::Bool(a < b),
                    _ => lt_values(&lhs, &rhs),
                });
            }
            0x15 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => int_rem(*a, *b),
                    _ => {
                        if let Some(message) = bigint_range_error(0x15, &lhs, &rhs) {
                            let thrown = create_native_error(heap, "RangeError", message.to_string());
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        mod_values(&lhs, &rhs)
                    }
                });
            }
            0x16 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                if let Some(message) = bigint_range_error(0x16, &lhs, &rhs) {
                    let thrown = create_native_error(heap, "RangeError", message.to_string());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                state.stack.push(pow_values(&lhs, &rhs));
            }

            // ---- Comparison / Equality ----
            0x17 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(Value::Bool(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => a == b,
                    _ => strict_eq(&lhs, &rhs),
                }));
            }
            0x18 => {
                let val = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(Value::Bool(!is_truthy(&val)));
            }
            0x19 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => Value::Bool(a <= b),
                    _ => lte_values(&lhs, &rhs),
                });
            }
            0x1a => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => Value::Bool(a > b),
                    _ => gt_values(&lhs, &rhs),
                });
            }
            0x1b => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => Value::Bool(a >= b),
                    _ => gte_values(&lhs, &rhs),
                });
            }
            0x1c => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(Value::Bool(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => a != b,
                    _ => !strict_eq(&lhs, &rhs),
                }));
            }
            0x2a => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(Value::Bool(loose_eq(&lhs, &rhs)));
            }
            0x2b => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(Value::Bool(!loose_eq(&lhs, &rhs)));
            }
            0x1d => {
                let val = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(Value::String(crate::runtime::heap::shapes::name(super::ops::type_name(&val, heap))));
            }

            // ---- Bitwise ----
            0x1e | 0x1f if matches!((state.stack.last(), state.stack.len().checked_sub(2).and_then(|at| state.stack.get(at))), (Some(Value::BigInt(_)), Some(Value::BigInt(_)))) => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(primitive_binary(op, &lhs, &rhs));
            }
            0x1e => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                let shift = (rhs.to_i32() as u32) & 0x1f;
                state
                    .stack
                    .push(Value::Int(lhs.to_i32().wrapping_shl(shift)));
            }
            0x1f => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                let shift = (rhs.to_i32() as u32) & 0x1f;
                state
                    .stack
                    .push(Value::Int(lhs.to_i32().wrapping_shr(shift)));
            }
            0x23 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                let shift = (rhs.to_i32() as u32) & 0x1f;
                state
                    .stack
                    .push(uint32_value((lhs.to_i32() as u32).wrapping_shr(shift)));
            }
            0x24 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => Value::Int(a & b),
                    _ => primitive_binary(op, &lhs, &rhs),
                });
            }
            0x25 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => Value::Int(a | b),
                    _ => primitive_binary(op, &lhs, &rhs),
                });
            }
            0x26 => {
                let rhs = state.stack.pop().ok_or_else(underflow)?;
                let lhs = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(match (&lhs, &rhs) {
                    (Value::Int(a), Value::Int(b)) => Value::Int(a ^ b),
                    _ => primitive_binary(op, &lhs, &rhs),
                });
            }
            0x27 => {
                let val = state.stack.pop().ok_or_else(underflow)?;
                state.stack.push(bitwise_not(&val));
            }
            0x28 => {
                let constructor = state.stack.pop().ok_or_else(underflow)?;
                let value = state.stack.pop().ok_or_else(underflow)?;
                state
                    .stack
                    .push(Value::Bool(instanceof_check(&value, &constructor, heap)));
            }
            // A key that is an object converts to a primitive first, which may run script; the
            // instruction then runs again with the primitive.
            0x54 | 0x29 | 0x2c | 0x55 if key_needs_conversion(&state, op, trace_pc, heap) => {
                let key = state.stack.remove(key_index(&state, op));
                state.key_converted = matches!(op, 0x55 | 0x2c).then_some((state.frames.len(), trace_pc));
                state.frames[frame_idx].pc = trace_pc;
                let step = to_primitive_with(key, Hint::String, heap, Vec::new(), |_, primitive, _| NativeStep::Done(primitive));
                if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                    return Ok(completion);
                }
                continue;
            }
            0x2c => {
                let converted = state.key_converted.take() == Some((state.frames.len(), trace_pc));
                let (obj, key) = if converted {
                    let key = state.stack.pop().ok_or_else(underflow)?;
                    (state.stack.pop().ok_or_else(underflow)?, key)
                } else {
                    let obj = state.stack.pop().ok_or_else(underflow)?;
                    (obj, state.stack.pop().ok_or_else(underflow)?)
                };
                let key_text = value_to_prop_key_with_heap(&key, heap);
                state.frames[frame_idx].pc = pc;
                match proxy_has(program, heap, &mut state, &chunk, trace_pc, &obj, &key_text)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                match in_check(&key, &obj, heap) {
                    Ok(result) => state.stack.push(Value::Bool(result)),
                    Err(msg) => {
                        // A TypeError the script can catch, like any other.
                        let thrown = normalize_builtin_throw_value(heap, Value::String(JsStr::from(msg)));
                        state.frames[frame_idx].pc = pc;
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                }
            }
            0x29 => {
                let key = state.stack.pop().ok_or_else(underflow)?;
                let obj_val = state.stack.pop().ok_or_else(underflow)?;
                let key_str = value_to_prop_key_with_heap(&key, heap);
                state.frames[frame_idx].pc = pc;
                match proxy_delete(program, heap, &mut state, &chunk, trace_pc, &obj_val, &key_str)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                let result = match &obj_val {
                    Value::Object(id) => {
                        heap.getprop_cache.borrow_mut().invalidate(*id, false, &key_str);
                        if heap.deletion_allowed(*id, &key_str) {
                            heap.delete_prop(*id, &key_str);
                            true
                        } else if chunk.is_strict {
                            let thrown = create_native_error(
                                heap,
                                "TypeError",
                                format!("Cannot delete property '{key_str}' of object"),
                            );
                            if let Some(completion) =
                                propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)?
                            {
                                return Ok(completion);
                            }
                            continue;
                        } else {
                            false
                        }
                    }
                    Value::Null | Value::Undefined => {
                        let thrown = create_native_error(heap, "TypeError", format!("Cannot convert undefined or null to object (deleting '{key_str}')"));
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    other => {
                        ensure_prototype_for_read(other, &key_str, program, heap);
                        builtins::proxy::ordinary_delete(other, &key_str, heap)
                    }
                };
                if !result && chunk.is_strict {
                    let thrown = delete_error(heap, &key_str);
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                state.stack.push(Value::Bool(result));
            }

            // ---- Control flow: Return / Throw / Finally ----
            0x20 => {
                if state.frames.len() == 1 && heap.has_jobs() {
                    // Microtask checkpoint before the run ends: the jobs run,
                    // then this Return runs again with the same value.
                    let top = state.frames[0].stack_base + state.frames[0].num_locals;
                    let value = if state.stack.len() > top { state.stack.pop().unwrap_or(Value::Undefined) } else { Value::Undefined };
                    state.frames[0].pc = trace_pc;
                    let step = builtins::promise::run_jobs(heap, value);
                    if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                        return Ok(completion);
                    }
                    continue;
                }
                if chunk.derived_constructor
                    && let Some(frame) = state.frames.last()
                    && state.stack.len() > frame.stack_base + frame.num_locals
                    && let Some(returned) = state.stack.last()
                    && !matches!(returned, Value::Undefined)
                    && !builtins::native_call::is_object(returned)
                {
                    state.frames[frame_idx].pc = pc;
                    let missing = matches!(returned, Value::Uninit);
                    if heap.has_realms() {
                        let caller = frame_idx.checked_sub(1).and_then(|below| state.frames[below].dynamic_function_id);
                        heap.enter_realm(caller.map_or(first_realm, |function| heap.function_realm(&Value::DynamicFunction(function))));
                    }
                    let thrown = if missing {
                        create_native_error(heap, "ReferenceError", "Must call super constructor in derived class before returning from it".into())
                    } else {
                        create_native_error(heap, "TypeError", "Derived constructors may only return object or undefined".into())
                    };
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                if state.leave_plain_call() {
                    continue;
                }
                let popped = state.frames.pop();
                let callee_stack_base = popped.as_ref().map(|f| f.stack_base).unwrap_or(0);
                let callee_locals_top = popped
                    .as_ref()
                    .map(|f| f.stack_base + f.num_locals)
                    .unwrap_or(0);
                let val = if state.stack.len() > callee_locals_top {
                    state.stack.pop().unwrap_or(Value::Undefined)
                } else {
                    Value::Undefined
                };
                if let Some(ref f) = popped
                    && f.is_dynamic
                {
                    state.chunks_stack.pop();
                }
                let async_generator = popped
                    .as_ref()
                    .and_then(|f| f.generator_id)
                    .filter(|id| heap.get_generator(*id).is_some_and(|gs| gs.async_requests.is_some()));
                let result = if let Some(gen_id) = async_generator {
                    builtins::generator::settle_request(gen_id, heap, Ok(val), true);
                    Value::Undefined
                } else if let Some(ref f) = popped {
                    if f.is_async {
                        // The async function's promise resolves with what it returned.
                        let promise_id = finish_async(heap, f);
                        heap.resolve_promise(promise_id, val);
                        Value::Promise(promise_id)
                    } else if let Some(gen_id) = f.generator_id {
                        // Generator function body completed: return {value, done: true}
                        if let Some(gs) = heap.get_generator_mut(gen_id) {
                            gs.status = crate::runtime::GeneratorStatus::Completed;
                            if std::mem::take(&mut gs.stepping) {
                                state.stack.truncate(callee_stack_base);
                                state.stack.extend([Value::Bool(true), Value::Bool(false)]);
                                continue;
                            }
                        }
                        let obj_id = heap.alloc_object();
                        heap.set_prop(obj_id, "value", val);
                        heap.set_prop(obj_id, "done", Value::Bool(true));
                        Value::Object(obj_id)
                    } else if let Some(obj_id) = f.new_object {
                        if matches!(
                            val,
                            Value::Object(_)
                                | Value::Array(_)
                                | Value::Map(_)
                                | Value::Set(_)
                                | Value::Date(_)
                                | Value::Function(_)
                                | Value::DynamicFunction(_)
                                | Value::Builtin(_)
                                | Value::BoundBuiltin(_, _, _)
                                | Value::BoundFunction(_)
                                | Value::Generator(_)
                                | Value::Promise(_)
                        ) {
                            val
                        } else if matches!(f.this_value, Value::Object(id) if id == obj_id) {
                            Value::Object(obj_id)
                        } else {
                            // A derived constructor rebound `this` through `super(...)`.
                            f.this_value.clone()
                        }
                    } else if matches!(val, Value::Undefined) && !matches!(f.new_target, Value::Undefined) {
                        // Called by `super(...)`: the class below goes on with this one's `this`.
                        f.this_value.clone()
                    } else {
                        val
                    }
                } else {
                    val
                };
                state.stack.truncate(callee_stack_base);
                if state.frames.is_empty() {
                    return Ok(Completion::Return(result));
                }
                if let Some(chain) = popped.as_ref().and_then(|f| state.native_chains.remove(f.id)) {
                    let (caller_chunk_index, caller_is_dynamic, caller_pc) = {
                        let caller = state.frames.last().ok_or_else(underflow)?;
                        (caller.chunk_index, caller.is_dynamic, caller.pc)
                    };
                    let caller_chunk =
                        resolve_active_chunk(program, &state, caller_chunk_index, caller_is_dynamic)?;
                    if let Some(completion) = continue_chain(
                        program,
                        heap,
                        &mut state,
                        caller_chunk.as_chunk(),
                        caller_pc.saturating_sub(1),
                        chain,
                        Next::Value(result),
                    )? {
                        return Ok(completion);
                    }
                    continue;
                }
                let (result, refused) = match popped.as_ref().and_then(|f| state.strict_traps.remove(&f.id)) {
                    Some(check) => match settle_trap(heap, check, result) {
                        Ok(settled) => (settled, None),
                        Err(thrown) => (Value::Undefined, Some(thrown)),
                    },
                    None => (result, None),
                };
                if let Some(thrown) = refused {
                    if let Some(f) = popped.as_ref() {
                        state.discard_returns.remove(&f.id);
                    }
                    let (caller_chunk_index, caller_is_dynamic, caller_pc) = {
                        let caller = state.frames.last().ok_or_else(underflow)?;
                        (caller.chunk_index, caller.is_dynamic, caller.pc)
                    };
                    let caller_chunk = resolve_active_chunk(program, &state, caller_chunk_index, caller_is_dynamic)?;
                    if let Some(completion) =
                        propagate_call_throw(program, heap, &mut state, caller_chunk.as_chunk(), caller_pc.saturating_sub(1), thrown)?
                    {
                        return Ok(completion);
                    }
                    continue;
                }
                if !popped.as_ref().is_some_and(|f| state.discard_returns.remove(&f.id)) {
                    state.stack.push(result);
                }
            }
            0x21 => {
                let val = state.stack.pop().ok_or_else(underflow)?;
                if let Some(completion) =
                    propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, val)?
                {
                    return Ok(completion);
                }
                continue;
            }
            0x22 | 0x3a => {
                let slot = if op == 0x3a {
                    let slot = read_u16(code, pc) as usize;
                    pc += 2;
                    slot
                } else {
                    let slot = read_u8(code, pc) as usize;
                    pc += 1;
                    slot
                };
                if state.frames[frame_idx].rethrow_after_finally {
                    state.frames[frame_idx].rethrow_after_finally = false;
                    let thrown_val = state
                        .stack
                        .get(stack_base + slot)
                        .map(|local| heap.local(local).clone())
                        .unwrap_or(Value::Undefined);
                    if let Some(completion) = propagate_call_throw(
                        program, heap, &mut state, &chunk, trace_pc, thrown_val,
                    )? {
                        return Ok(completion);
                    }
                    continue;
                }
            }

            // ---- Jumps ----
            0x30 => {
                let offset = read_i16(code, pc);
                pc += 2;
                let val = state.stack.pop().ok_or_else(underflow)?;
                if !is_truthy(&val) {
                    pc = apply_relative_jump(pc, offset, code.len())?;
                }
            }
            0x31 => {
                let offset = read_i16(code, pc);
                pc += 2;
                pc = apply_relative_jump(pc, offset, code.len())?;
            }
            // Wide jumps: 32-bit offsets.
            0x64..=0x66 => {
                let offset = i32::from_le_bytes([code[pc], code[pc + 1], code[pc + 2], code[pc + 3]]);
                pc += 4;
                let taken = match op {
                    0x64 => !is_truthy(&state.stack.pop().ok_or_else(underflow)?),
                    0x66 => is_nullish(&state.stack.pop().ok_or_else(underflow)?),
                    _ => true,
                };
                if taken {
                    pc = pc
                        .checked_add_signed(offset as isize)
                        .filter(|target| *target <= code.len())
                        .ok_or(VmError::InvalidJumpTarget { pc, offset: offset.clamp(i16::MIN as i32, i16::MAX as i32) as i16 })?;
                }
            }
            0x32 => {
                let offset = read_i16(code, pc);
                pc += 2;
                let val = state.stack.pop().ok_or_else(underflow)?;
                if is_nullish(&val) {
                    pc = apply_relative_jump(pc, offset, code.len())?;
                }
            }

            // ---- Call (static target) ----
            0x40 => {
                let func_idx = read_u8(code, pc) as usize;
                let argc = read_u8(code, pc + 1) as usize;
                pc += 2;
                let args = pop_args(&mut state.stack, argc)?;

                if let Some(callee) = program.chunks.get(func_idx) {
                    if callee.is_generator {
                        let gen_id = create_generator_state_static(
                            heap,
                            &program.shared_chunk(func_idx),
                            func_idx,
                            &args,
                            Value::Undefined,
                        );
                        start_generator(heap, &mut state, gen_id);
                        state.frames[frame_idx].pc = pc;
                        continue;
                    }

                    if let Some(value) =
                        state
                            .tiering
                            .maybe_execute(func_idx, callee, &args, &program.chunks)
                    {
                        state.stack.push(value);
                        state.frames[frame_idx].pc = pc;
                        continue;
                    }

                    let chunk_is_async = callee.is_async;
                    let callee_locals = setup_static_function_locals(callee, &args, func_idx, heap);
                    let num_locals = callee_locals.len();
                    let stack_base = state.stack.len();
                    state.stack.extend(callee_locals);
                    let frame_id = state.allocate_frame_id();
                    state.frames.push(Frame {
                        id: frame_id,
                        chunk_index: func_idx,
                        is_dynamic: false,
                        pc: 0,
                        stack_base,
                        num_locals,
                        this_value: Value::Undefined,
                        rethrow_after_finally: false,
                        new_object: None,
                    new_target: Value::Undefined,
                        dynamic_function_id: None,
                        generator_id: None,
                        is_async: chunk_is_async,
                    });
                } else {
                    return Err(VmError::InvalidConstIndex(func_idx));
                }
            }

            // ---- CallBuiltin ----
            0x41 | 0x45 => {
                let builtin_id = if op == 0x45 {
                    let id = u32::from(read_u16(code, pc));
                    pc += 2;
                    id
                } else {
                    let id = u32::from(read_u8(code, pc));
                    pc += 1;
                    id
                };
                let argc = read_u8(code, pc) as usize;
                pc += 1;
                let call_pc = trace_pc;
                // A method compiled to a builtin by name (`x.get(k)` as `Map.get`) on a
                // nullish receiver throws what the property read would have thrown.
                if argc >= 1
                    && matches!(state.stack.get(state.stack.len().wrapping_sub(argc)), Some(Value::Undefined | Value::Null))
                    && heap.builtin_is_method(builtin_id)
                    && builtins::category(builtin_id) != "Proxy"
                {
                    let receiver = state.stack[state.stack.len() - argc].clone();
                    state.stack.truncate(state.stack.len() - argc);
                    let thrown = create_native_error(
                        heap,
                        "TypeError",
                        format!("Cannot read properties of {} (reading '{}')", receiver, builtins::name(builtin_id)),
                    );
                    if let Some(completion) =
                        propagate_call_throw(program, heap, &mut state, &chunk, call_pc, thrown)?
                    {
                        return Ok(completion);
                    }
                    continue;
                }
                let mut eval_scope_writeback_targets: Option<HashMap<String, usize>> = None;
                let is_direct_eval_call = builtins::category(builtin_id) == "Global"
                    && builtins::name(builtin_id) == "eval";
                let replaced = is_direct_eval_call.then(|| heap.get_prop(heap.realm.global_object_id, "eval")).filter(|now| !matches!(now, Value::Undefined) && *now != Value::Builtin(builtin_id | heap.realm_tag()));
                if let Some(callee) = replaced {
                    let args = pop_args(&mut state.stack, argc)?;
                    state.frames[frame_idx].pc = pc;
                    if let Some(completion) = handle_apply_invoke(program, heap, &mut state, chunk, call_pc, callee, Value::Undefined, args, None)? {
                        return Ok(completion);
                    }
                    continue;
                }
                if is_direct_eval_call {
                    let (eval_scope_bindings, writeback_targets) =
                        collect_eval_scope_bindings(
                            program,
                            &state,
                            heap,
                            chunk
                                .eval_scopes
                                .iter()
                                .find(|site| site.0 as usize == call_pc)
                                .map(|site| site.2.as_slice())
                                .unwrap_or(&[]),
                        );
                    let site = chunk.eval_scopes.iter().find(|site| site.0 as usize == call_pc);
                    heap.eval_flags = site.map_or(0, |site| site.1);
                    heap.eval_lexical = site.map(|site| site.3.clone()).unwrap_or_default();
                    heap.eval_foreign = site.map(|site| site.4.clone()).unwrap_or_default();
                    heap.eval_fixed = site.map(|site| site.5.clone()).unwrap_or_default();
                    heap.set_eval_scope_bindings(eval_scope_bindings);
                    heap.direct_eval = true;
                    heap.eval_strict = chunk.is_strict;
                    heap.eval_in_global = chunk.declared_name().as_deref() == Some("__liora_script__");
                    eval_scope_writeback_targets = Some(writeback_targets);
                }
                note_error_frames(heap, builtin_id, program, &state, chunk, trace_pc);
                let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                let here = builtin_id | ctx.heap.realm_tag();
                let builtin_result = execute_builtin_in(&mut state, &[], &mut ctx, here, argc);
                if let Some(writeback_targets) = &eval_scope_writeback_targets {
                    let updated_eval_bindings = heap.eval_scope_bindings();
                    sync_eval_scope_bindings_to_stack(
                        &mut state,
                        writeback_targets,
                        updated_eval_bindings,
                        heap,
                    );
                    heap.clear_eval_scope_bindings();
                    heap.direct_eval = false;
                }
                match builtin_result {
                    Ok(BuiltinResult::Push(v)) => {
                        state.stack.push(v);
                    }
                    Ok(BuiltinResult::Throw(v)) => {
                        let thrown = normalize_builtin_throw_value(heap, v);
                        if let Some(completion) = propagate_call_throw(
                            program, heap, &mut state, &chunk, call_pc, thrown,
                        )? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    Ok(BuiltinResult::Invoke {
                        callee,
                        this_arg,
                        args,
                        new_object,
                    }) => {
                        if let Some(c) = handle_apply_invoke(
                            program, heap, &mut state, chunk, call_pc, callee, this_arg, args,
                            new_object,
                        )? {
                            return Ok(c);
                        }
                    }
                    Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                        if let Err(()) = resume_generator(heap, &mut state, gen_id, sent_value, throwing) {
                            state.stack.push(Value::Undefined);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }

            // ---- CallMethod (dynamic target) ----
            0x42 => {
                let argc = read_u8(code, pc) as usize;
                pc += 1;
                let call_pc = trace_pc;
                if state.enter_plain_call(program, heap, argc) {
                    state.frames[frame_idx].pc = pc;
                    continue;
                }
                let at = state.stack.len().checked_sub(argc + 2).ok_or_else(underflow)?;
                if let Value::Builtin(builtin_id) = state.stack[at + 1] {
                    if argc == 1
                        && builtin_id == builtins::ARRAY_PUSH_BUILTIN_ID
                        && let Value::Array(array) = state.stack[at]
                        && !heap.array_restricted(array)
                    {
                        let value = state.stack.pop().ok_or_else(underflow)?;
                        state.stack.truncate(at);
                        heap.array_push(array, value);
                        state.stack.push(Value::Int(heap.array_len(array) as i32));
                        state.frames[frame_idx].pc = pc;
                        continue;
                    }
                    let with_receiver = heap.builtin_takes_receiver(builtin_id);
                    if with_receiver {
                        state.stack.remove(at + 1);
                    } else {
                        state.stack.drain(at..at + 2);
                    }
                    note_error_frames(heap, builtin_id, program, &state, chunk, trace_pc);
                    let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                    let result = execute_builtin_in(&mut state, &[], &mut ctx, builtin_id, argc + usize::from(with_receiver))?;
                    let threw = matches!(result, BuiltinResult::Throw(_));
                    if let Some(completion) = settle_builtin(program, heap, &mut state, chunk, call_pc, result)? {
                        return Ok(completion);
                    }
                    if threw {
                        continue;
                    }
                    if frame_idx < state.frames.len() && state.frames[frame_idx].pc == frame_pc {
                        state.frames[frame_idx].pc = pc;
                    }
                    continue;
                }
                if state.refuses_call(program, heap, &state.stack[at + 1]) {
                    let thrown = class_call_error(heap, &state.stack[at + 1]);
                    state.stack.truncate(at);
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, chunk, call_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                let args = pop_args(&mut state.stack, argc)?;
                let callee = state.stack.pop().ok_or_else(underflow)?;
                let receiver = state.stack.pop().ok_or_else(underflow)?;
                match callee {
                    Value::DynamicFunction(heap_idx) => {
                        // Sloppy callees see the global object (LoadThis); strict ones
                        // keep undefined or null.
                        let this_value = receiver;
                        let callee_chunk = heap.ready_function(heap_idx).ok_or(VmError::InvalidConstIndex(heap_idx))?;
                        if callee_chunk.is_generator {
                            let gen_id = create_generator_state(
                                heap,
                                &callee_chunk,
                                heap_idx,
                                true,
                                &args,
                                this_value.clone(),
                            );
                            start_generator(heap, &mut state, gen_id);
                            state.frames[frame_idx].pc = pc;
                            continue;
                        }
                        if !dynamic_chunk_has_captures(heap, heap_idx, &callee_chunk)
                            && let Some(value) =
                                state
                                    .tiering
                                    .maybe_execute_dynamic(heap_idx, &callee_chunk, &args)
                        {
                            state.stack.push(value);
                            state.frames[frame_idx].pc = pc;
                            continue;
                        }
                        let chunk_is_async = callee_chunk.is_async;
                        let callee_locals =
                            setup_dynamic_function_locals(&callee_chunk, &args, heap_idx, heap);
                        let num_locals = callee_locals.len();
                        let stack_base = state.stack.len();
                        state.stack.extend(callee_locals);
                        state.place_captures(stack_base, num_locals, heap_idx, heap);
                        state.chunks_stack.push(callee_chunk);
                        let frame_id = state.allocate_frame_id();
                        state.frames.push(Frame {
                            id: frame_id,
                            chunk_index: state.chunks_stack.len() - 1,
                            is_dynamic: true,
                            pc: 0,
                            stack_base,
                            num_locals,
                            this_value,
                            rethrow_after_finally: false,
                            new_object: None,
                    new_target: Value::Undefined,
                            dynamic_function_id: Some(heap_idx),
                            generator_id: None,
                            is_async: chunk_is_async,
                        });
                    }
                    Value::Function(func_idx) => {
                        // Sloppy callees see the global object (LoadThis); strict ones
                        // keep undefined or null.
                        let this_value = receiver;
                        if let Some(callee_chunk) = program.chunks.get(func_idx) {
                            if callee_chunk.is_generator {
                                let gen_id = create_generator_state_static(
                                    heap,
                                    &program.shared_chunk(func_idx),
                                    func_idx,
                                    &args,
                                    this_value.clone(),
                                );
                                start_generator(heap, &mut state, gen_id);
                                state.frames[frame_idx].pc = pc;
                                continue;
                            }

                            if let Some(value) = state.tiering.maybe_execute(
                                func_idx,
                                callee_chunk,
                                &args,
                                &program.chunks,
                            ) {
                                state.stack.push(value);
                                state.frames[frame_idx].pc = pc;
                                continue;
                            }

                            let chunk_is_async = callee_chunk.is_async;
                            let callee_locals =
                                setup_static_function_locals(callee_chunk, &args, func_idx, heap);
                            let callee_stack_base = state.stack.len();
                            state.stack.extend(callee_locals);
                            let frame_id = state.allocate_frame_id();
                            state.frames.push(Frame {
                                id: frame_id,
                                chunk_index: func_idx,
                                is_dynamic: false,
                                pc: 0,
                                stack_base: callee_stack_base,
                                num_locals: state.stack.len() - callee_stack_base,
                                this_value: this_value.clone(),
                                rethrow_after_finally: false,
                                new_object: None,
                    new_target: Value::Undefined,
                                dynamic_function_id: None,
                                generator_id: None,
                                is_async: chunk_is_async,
                            });
                        } else {
                            return Err(VmError::InvalidConstIndex(func_idx));
                        }
                    }
                    Value::BoundFunction(bound) => {
                        let mut merged = bound.args.clone();
                        merged.extend(args);
                        if let Some(c) = handle_apply_invoke(
                            program,
                            heap,
                            &mut state,
                            chunk,
                            call_pc,
                            bound.target.clone(),
                            bound.this.clone(),
                            merged,
                            None,
                        )? {
                            return Ok(c);
                        }
                    }
                    Value::BoundBuiltin(_append_target, builtin_id, bound_val) => {
                        let mut call_args = Vec::with_capacity(args.len() + 1);
                        call_args.push(bound_val.as_ref().clone());
                        call_args.extend(args);
                        for v in &call_args {
                            state.stack.push(v.clone());
                        }
                        let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                        match execute_builtin_in(&mut state, &[], &mut ctx, builtin_id, call_args.len()) {
                            Ok(BuiltinResult::Push(v)) => {
                                state.stack.push(v);
                            }
                            Ok(BuiltinResult::Throw(v)) => {
                                let thrown = normalize_builtin_throw_value(heap, v);
                                if let Some(completion) = propagate_call_throw(
                                    program, heap, &mut state, &chunk, call_pc, thrown,
                                )? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            Ok(BuiltinResult::Invoke {
                                callee,
                                this_arg,
                                args,
                                new_object,
                            }) => {
                                if let Some(c) = handle_apply_invoke(
                                    program, heap, &mut state, chunk, call_pc, callee, this_arg,
                                    args, new_object,
                                )? {
                                    return Ok(c);
                                }
                            }
                            Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                                if let Err(()) =
                                    resume_generator(heap, &mut state, gen_id, sent_value, throwing)
                                {
                                    state.stack.push(Value::Undefined);
                                }
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Value::Object(obj_id) => {
                        if let Value::Builtin(builtin_id) = heap.get_prop(obj_id, "__call__") {
                            let native = heap.host_function_binding(obj_id).is_some() || heap.is_proxy_object(obj_id);
                            if native { state.stack.push(Value::Object(obj_id)); }
                            let with_receiver = native || heap.builtin_takes_receiver(builtin_id);
                            if with_receiver {
                                state.stack.push(receiver);
                            }
                            for a in &args {
                                state.stack.push(a.clone());
                            }
                            note_error_frames(heap, builtin_id, program, &state, chunk, trace_pc);
                            let super_call = state.takes_super_construct(builtin_id, native, heap);
                            let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                            ctx.heap.constructing_builtin = super_call;
                            let outcome = execute_builtin_in(&mut state, &[], &mut ctx, builtin_id, argc + usize::from(with_receiver) + usize::from(native));
                            ctx.heap.constructing_builtin = false;
                            match outcome
                            {
                                Ok(BuiltinResult::Push(v)) => {
                                    state.stack.push(v);
                                }
                                Ok(BuiltinResult::Throw(v)) => {
                                    let thrown = normalize_builtin_throw_value(heap, v);
                                    if let Some(completion) = propagate_call_throw(
                                        program, heap, &mut state, &chunk, call_pc, thrown,
                                    )? {
                                        return Ok(completion);
                                    }
                                    continue;
                                }
                                Ok(BuiltinResult::Invoke {
                                    callee,
                                    this_arg,
                                    args,
                                    new_object,
                                }) => {
                                    if let Some(c) = handle_apply_invoke(
                                        program, heap, &mut state, chunk, call_pc, callee,
                                        this_arg, args, new_object,
                                    )? {
                                        return Ok(c);
                                    }
                                }
                                Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                                    if let Err(()) =
                                        resume_generator(heap, &mut state, gen_id, sent_value, throwing)
                                    {
                                        state.stack.push(Value::Undefined);
                                    }
                                }
                                Err(e) => return Err(e),
                            }
                        } else if matches!(heap.get_prop(obj_id, "__call__"), Value::BoundBuiltin(_, _, _)) {
                            let call = heap.get_prop(obj_id, "__call__");
                            if let Some(c) = handle_apply_invoke(
                                program, heap, &mut state, chunk, call_pc, call, receiver, args, None,
                            )? {
                                return Ok(c);
                            }
                        } else if heap.is_html_dda_object(obj_id) {
                            state.stack.push(Value::Null);
                        } else {
                            let thrown = create_native_error(
                                heap,
                                "TypeError",
                                named_not_callable(&chunk, call_pc, "callee is not a function (got object)"),
                            );
                            if let Some(completion) = propagate_call_throw(
                                program, heap, &mut state, &chunk, call_pc, thrown,
                            )? {
                                return Ok(completion);
                            }
                            continue;
                        }
                    }
                    _ => {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            not_callable_error(&chunk, call_pc, &callee, &receiver),
                        );
                        if let Some(completion) = propagate_call_throw(
                            program, heap, &mut state, &chunk, call_pc, thrown,
                        )? {
                            return Ok(completion);
                        }
                        continue;
                    }
                }
            }

            // ---- NewCall (static target) ----
            0x43 => {
                let func_idx = read_u8(code, pc) as usize;
                let argc = read_u8(code, pc + 1) as usize;
                pc += 2;
                if !builtins::is_constructor(&Value::Function(func_idx), Some(program), heap) {
                    let thrown = create_native_error(heap, "TypeError", "not a constructor".into());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                let prototype_id = heap.ensure_function_prototype(func_idx);
                let obj_id = heap.alloc_object_with_prototype(Some(prototype_id));
                let args = pop_args(&mut state.stack, argc)?;
                if let Some(callee) = program.chunks.get(func_idx) {
                    let callee_locals = setup_static_function_locals(callee, &args, func_idx, heap);
                    let stack_base = state.stack.len();
                    state.stack.extend(callee_locals);
                    let frame_id = state.allocate_frame_id();
                    state.frames.push(Frame {
                        id: frame_id,
                        chunk_index: func_idx,
                        is_dynamic: false,
                        pc: 0,
                        stack_base,
                        num_locals: state.stack.len() - stack_base,
                        this_value: Value::Object(obj_id),
                        rethrow_after_finally: false,
                        new_object: Some(obj_id),
                    new_target: Value::Function(func_idx),
                        dynamic_function_id: None,
                        generator_id: None,
                        is_async: false,
                    });
                } else {
                    return Err(VmError::InvalidConstIndex(func_idx));
                }
            }

            0x3d => {
                state.define_next = true;
            }
            0x3c => {
                // The running closure: its dynamic id, or the static function it is.
                let frame = &state.frames[frame_idx];
                let callee = match frame.dynamic_function_id {
                    Some(id) => Value::DynamicFunction(id),
                    None if frame.is_dynamic => Value::Undefined,
                    None => Value::Function(frame.chunk_index),
                };
                state.stack.push(callee);
            }

            0x67 => {
                let target = state.frames[frame_idx].new_target.clone();
                state.stack.push(target);
            }
            0x68 => {
                let value = state.stack.pop().ok_or_else(underflow)?;
                state.pending_new_target = Some(value);
            }
            0x46 => {
                let result = state.stack.pop().ok_or_else(underflow)?;
                let current = state.frames[frame_idx].this_value.clone();
                let bound = heap.bind_super_result(&current, result);
                state.frames[frame_idx].this_value = bound.clone();
                state.stack.push(bound);
            }
            // ---- NewMethod (dynamic target) ----
            0x44 => {
                let argc = read_u8(code, pc) as usize;
                pc += 1;
                if state.enter_plain_construct(program, heap, argc) {
                    state.frames[frame_idx].pc = pc;
                    continue;
                }
                let args = pop_args(&mut state.stack, argc)?;
                let callee = state.stack.pop().ok_or_else(underflow)?;
                if !builtins::is_constructor(&callee, Some(program), heap) {
                    let thrown = create_native_error(heap, "TypeError", "not a constructor".into());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                let obj_id = match &callee {
                    Value::Function(func_idx) => {
                        let prototype_id = heap.ensure_function_prototype(*func_idx);
                        heap.alloc_object_with_prototype(Some(prototype_id))
                    }
                    Value::DynamicFunction(dyn_idx) => {
                        let prototype_id = heap.ensure_dynamic_function_prototype(*dyn_idx);
                        heap.alloc_object_with_prototype(Some(prototype_id))
                    }
                    // A built-in constructor object: the new object inherits
                    // from its `prototype` (`new String("a")` is a String).
                    Value::Object(ctor) => match heap.get_prop(*ctor, "prototype") {
                        Value::Object(prototype_id) => heap.alloc_object_with_prototype(Some(prototype_id)),
                        _ => heap.alloc_object(),
                    },
                    // `new` on a bound function builds the object its target
                    // would: it inherits from the target's `prototype`.
                    Value::BoundFunction(bound) => match &bound.target {
                        Value::Function(func_idx) => {
                            let prototype_id = heap.ensure_function_prototype(*func_idx);
                            heap.alloc_object_with_prototype(Some(prototype_id))
                        }
                        Value::DynamicFunction(dyn_idx) => {
                            let prototype_id = heap.ensure_dynamic_function_prototype(*dyn_idx);
                            heap.alloc_object_with_prototype(Some(prototype_id))
                        }
                        Value::Object(ctor) => match heap.get_prop(*ctor, "prototype") {
                            Value::Object(prototype_id) => heap.alloc_object_with_prototype(Some(prototype_id)),
                            _ => heap.alloc_object(),
                        },
                        _ => heap.alloc_object(),
                    },
                    _ => heap.alloc_object(),
                };
                let receiver = Value::Object(obj_id);
                match callee {
                    Value::Builtin(builtin_id) => {
                        let with_receiver = heap.builtin_takes_receiver(builtin_id);
                        if with_receiver {
                            state.stack.push(receiver);
                        }
                        for a in &args {
                            state.stack.push(a.clone());
                        }
                        note_error_frames(heap, builtin_id, program, &state, chunk, trace_pc);
                        let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                        match execute_builtin_in(&mut state, &[], &mut ctx, builtin_id, argc + usize::from(with_receiver)) {
                            Ok(BuiltinResult::Push(v)) => {
                                state.stack.push(v);
                            }
                            Ok(BuiltinResult::Throw(v)) => {
                                let thrown = normalize_builtin_throw_value(heap, v);
                                if let Some(completion) = propagate_call_throw(
                                    program, heap, &mut state, &chunk, trace_pc, thrown,
                                )? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            Ok(BuiltinResult::Invoke {
                                callee,
                                this_arg,
                                args,
                                new_object,
                            }) => {
                                if let Some(c) = handle_apply_invoke(
                                    program, heap, &mut state, chunk, trace_pc, callee, this_arg,
                                    args, new_object,
                                )? {
                                    return Ok(c);
                                }
                            }
                            Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                                if let Err(()) =
                                    resume_generator(heap, &mut state, gen_id, sent_value, throwing)
                                {
                                    state.stack.push(Value::Undefined);
                                }
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Value::DynamicFunction(heap_idx) => {
                        let callee_chunk = heap.ready_function(heap_idx).ok_or(VmError::InvalidConstIndex(heap_idx))?;
                        let callee_locals =
                            setup_dynamic_function_locals(&callee_chunk, &args, heap_idx, heap);
                        let num_locals = callee_locals.len();
                        let stack_base = state.stack.len();
                        state.stack.extend(callee_locals);
                        state.place_captures(stack_base, num_locals, heap_idx, heap);
                        state.chunks_stack.push(callee_chunk);
                        let frame_id = state.allocate_frame_id();
                        state.frames.push(Frame {
                            id: frame_id,
                            chunk_index: state.chunks_stack.len() - 1,
                            is_dynamic: true,
                            pc: 0,
                            stack_base,
                            num_locals,
                            this_value: receiver,
                            rethrow_after_finally: false,
                            new_object: Some(obj_id),
                    new_target: callee.clone(),
                            dynamic_function_id: Some(heap_idx),
                            generator_id: None,
                            is_async: false,
                        });
                    }
                    Value::Function(func_idx) => {
                        if let Some(callee_chunk) = program.chunks.get(func_idx) {
                            let callee_locals =
                                setup_static_function_locals(callee_chunk, &args, func_idx, heap);
                            let stack_base = state.stack.len();
                            state.stack.extend(callee_locals);
                            let frame_id = state.allocate_frame_id();
                            state.frames.push(Frame {
                                id: frame_id,
                                chunk_index: func_idx,
                                is_dynamic: false,
                                pc: 0,
                                stack_base,
                                num_locals: state.stack.len() - stack_base,
                                this_value: receiver.clone(),
                                rethrow_after_finally: false,
                                new_object: Some(obj_id),
                    new_target: callee.clone(),
                                dynamic_function_id: None,
                                generator_id: None,
                                is_async: false,
                            });
                        } else {
                            return Err(VmError::InvalidConstIndex(func_idx));
                        }
                    }
                    Value::BoundFunction(bound) => {
                        let mut merged = bound.args.clone();
                        merged.extend(args);
                        if let Some(c) = handle_apply_invoke(
                            program,
                            heap,
                            &mut state,
                            chunk,
                            trace_pc,
                            bound.target.clone(),
                            receiver,
                            merged,
                            Some(obj_id),
                        )? {
                            return Ok(c);
                        }
                    }
                    Value::Object(obj_id_callee) => {
                        if heap.is_proxy_object(obj_id_callee) {
                            state.frames[frame_idx].pc = pc;
                            match proxy_construct(program, heap, &mut state, &chunk, trace_pc, obj_id_callee, &args)? {
                                ProxyOutcome::Finished(completion) => return Ok(completion),
                                _ => continue,
                            }
                        }
                        if heap.host_function_binding(obj_id_callee).is_some() {
                            let thrown = create_native_error(heap, "TypeError", "host function is not a constructor".into());
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        if let Value::Builtin(builtin_id) = heap.get_prop(obj_id_callee, "__call__")
                        {
                            let with_receiver = heap.builtin_takes_receiver(builtin_id);
                            if with_receiver {
                                state.stack.push(receiver.clone());
                            }
                            for a in &args {
                                state.stack.push(a.clone());
                            }
                            note_error_frames(heap, builtin_id, program, &state, chunk, trace_pc);
                            let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                            ctx.heap.constructing_builtin = true;
                            ctx.heap.constructing_receiver = if let Value::Object(id) = &receiver { Some(*id) } else { None };
                            let outcome = execute_builtin_in(&mut state, &[], &mut ctx, builtin_id, argc + usize::from(with_receiver));
                            ctx.heap.constructing_builtin = false;
                            ctx.heap.constructing_receiver = None;
                            match outcome
                            {
                                Ok(BuiltinResult::Push(v)) => {
                                    let constructed = if matches!(
                                        v,
                                        Value::Object(_)
                                            | Value::Array(_)
                                            | Value::Map(_)
                                            | Value::Set(_)
                                            | Value::Date(_)
                                            | Value::Function(_)
                                            | Value::DynamicFunction(_)
                                            | Value::Builtin(_)
                                            | Value::BoundBuiltin(..)
                                            | Value::BoundFunction(..)
                                    ) {
                                        v
                                    } else {
                                        // `new String(x)`, `new Number(x)`, `new Boolean(x)`:
                                        // the new object wraps the converted primitive.
                                        if let Value::Object(id) = &receiver
                                            && matches!(v, Value::String(_) | Value::Number(_) | Value::Int(_) | Value::Bool(_))
                                            && builtins::category(builtin_id) == "Type"
                                        {
                                            heap.install_wrapped_primitive(*id, v.clone());
                                        }
                                        receiver.clone()
                                    };
                                    state.stack.push(constructed);
                                }
                                Ok(BuiltinResult::Throw(v)) => {
                                    let thrown = normalize_builtin_throw_value(heap, v);
                                    if let Some(completion) = propagate_call_throw(
                                        program, heap, &mut state, &chunk, trace_pc, thrown,
                                    )? {
                                        return Ok(completion);
                                    }
                                    continue;
                                }
                                Ok(BuiltinResult::Invoke {
                                    callee,
                                    this_arg,
                                    args,
                                    new_object,
                                }) => {
                                    if let Some(c) = handle_apply_invoke(
                                        program, heap, &mut state, chunk, trace_pc, callee,
                                        this_arg, args, new_object,
                                    )? {
                                        return Ok(c);
                                    }
                                }
                                Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                                    if let Err(()) =
                                        resume_generator(heap, &mut state, gen_id, sent_value, throwing)
                                    {
                                        state.stack.push(Value::Undefined);
                                    }
                                }
                                Err(e) => return Err(e),
                            }
                        } else if heap.is_html_dda_object(obj_id_callee) {
                            state.stack.push(Value::Null);
                        } else {
                            let thrown = create_native_error(
                                heap,
                                "TypeError",
                                named_not_callable(&chunk, trace_pc, "callee is not a function (got object)"),
                            );
                            if let Some(completion) = propagate_call_throw(
                                program, heap, &mut state, &chunk, trace_pc, thrown,
                            )? {
                                return Ok(completion);
                            }
                            continue;
                        }
                    }
                    _ => {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            not_callable_error(&chunk, trace_pc, &callee, &receiver),
                        );
                        if let Some(completion) = propagate_call_throw(
                            program, heap, &mut state, &chunk, trace_pc, thrown,
                        )? {
                            return Ok(completion);
                        }
                        continue;
                    }
                }
            }

            // ---- Objects / Arrays / Properties ----
            0x50 => {
                state.stack.push(Value::Object(heap.alloc_object()));
            }
            0x51 => {
                state.stack.push(Value::Array(heap.alloc_array()));
            }
            0x5c => {
                let (taken, total) = (code[pc] as usize, read_u16(code, pc + 1) as usize);
                pc += 3;
                let from = state.stack.len().checked_sub(taken).ok_or_else(underflow)?;
                let mut elements = Vec::with_capacity(total.max(taken));
                elements.extend(state.stack.drain(from..));
                state.stack.push(Value::Array(heap.alloc_array_of(elements)));
            }
            0x5a => {
                let value = state.stack.pop().ok_or_else(underflow)?;
                if let Some(Value::Array(array)) = state.stack.last() {
                    heap.array_push(*array, value);
                }
            }
            0x5b => {
                let iterator = state.stack.pop().ok_or_else(underflow)?;
                if let Value::Generator(id) = iterator
                    && builtins::generator::steps(id, heap)
                {
                    state.frames[frame_idx].pc = pc;
                    let _ = resume_generator(heap, &mut state, id, Value::Undefined, false);
                    if let Some(generator) = heap.get_generator_mut(id) {
                        generator.stepping = true;
                    }
                    continue;
                }
                let (value, stepped) = builtins::iterator::loop_step(&iterator, heap);
                state.stack.push(value);
                state.stack.push(Value::Bool(stepped));
            }
            0x4A..=0x4C => {
                let key_idx = match op {
                    0x4A => read_u8(code, pc) as usize,
                    0x4B => read_u16(code, pc) as usize,
                    _ => read_u32(code, pc) as usize,
                };
                pc += 1 << (op - 0x4A);
                let Some(ConstEntry::String(name)) = constants.get(key_idx) else {
                    return Err(VmError::InvalidConstIndex(key_idx));
                };
                if heap.lex_object().is_some()
                    && let Some(found) = lexical_global(heap, name)
                {
                    state.frames[frame_idx].pc = pc;
                    match found {
                        Ok(value) => {
                            pc += match code.get(pc) {
                                Some(0x52) => 2,
                                Some(0x57) => 3,
                                _ => 5,
                            };
                            state.frames[frame_idx].pc = pc;
                            state.stack.push(value);
                        }
                        Err(message) => {
                            let thrown = create_native_error(heap, "ReferenceError", message);
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                        }
                    }
                    continue;
                }
                let global = Value::Object(heap.global_object());
                if let Some(value) = heap.quick_read(&global, name)
                    && value != Value::Undefined
                {
                    // The read that follows is answered already.
                    pc += match code.get(pc) {
                        Some(0x52) => 2,
                        Some(0x57) => 3,
                        _ => 5,
                    };
                    state.frames[frame_idx].pc = pc;
                    state.stack.push(value);
                    continue;
                }
                state.frames[frame_idx].pc = pc;
                let id = heap.global_object();
                if !heap.object_has_property(id, name) && (!heap.is_host_named(id, name) || crate::host::named_via_host(id, name, heap).is_none()) {
                    let thrown = create_native_error(heap, "ReferenceError", format!("{name} is not defined"));
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                state.stack.push(global);
            }
            0x52 => {
                let key_idx = read_u8(code, pc) as usize;
                pc += 1;
                let obj = state.stack.pop().ok_or_else(underflow)?;
                if let Some(ConstEntry::String(key)) = constants.get(key_idx)
                    && let Some(value) = heap.quick_read(&obj, key)
                {
                    state.frames[frame_idx].pc = pc;
                    state.stack.push(value);
                    continue;
                }
                let key_str = match constants
                    .get(key_idx)
                    .ok_or(VmError::InvalidConstIndex(key_idx))?
                {
                    ConstEntry::String(s) => s.clone(),
                    ConstEntry::Int(n) => JsStr::from(n.to_string()),
                    _ => return Err(VmError::InvalidConstIndex(key_idx)),
                };
                state.frames[frame_idx].pc = pc;
                match proxy_get(program, heap, &mut state, &chunk, trace_pc, &obj, &key_str)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                if matches!(obj, Value::Undefined | Value::Null) {
                    let thrown = create_native_error(
                        heap,
                        "TypeError",
                        format!("Cannot read properties of {} (reading '{}')", obj, key_str),
                    );
                    if let Some(completion) =
                        propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)?
                    {
                        return Ok(completion);
                    }
                    continue;
                }
                if let Value::Object(id) = &obj
                    && let Some(getter) = heap.host_accessor(*id, &key_str).map(|a| a.get)
                {
                    let read = match getter {
                        Some(binding) => crate::host::call_via_host(binding, &obj, &[], heap),
                        None => Ok(Value::Undefined),
                    };
                    match read {
                        Ok(value) => state.stack.push(value),
                        Err(thrown) => {
                            if let Some(completion) = propagate_call_throw(
                                program, heap, &mut state, &chunk, trace_pc, thrown,
                            )? {
                                return Ok(completion);
                            }
                            continue;
                        }
                    }
                } else if let Some(holder) = heap.property_holder(&obj)
                    && let Some((getter, _)) = heap.js_accessor(holder, &key_str)
                {
                    if matches!(getter, Value::Undefined) {
                        state.stack.push(Value::Undefined);
                    } else if let Some(completion) = invoke_accessor(
                        program, heap, &mut state, &chunk, trace_pc, getter, obj.clone(), Vec::new(), false,
                    )? {
                        return Ok(completion);
                    }
                } else if let Some(holder) = inherited_accessor_holder(heap, &obj, &key_str)
                    && let Some(getter) = heap.accessor_getter(holder, &key_str)
                {
                    // An inherited accessor (`[].__proto__`) runs with the value as `this`.
                    if matches!(getter, Value::Undefined) {
                        state.stack.push(Value::Undefined);
                    } else if let Some(completion) = invoke_accessor(
                        program, heap, &mut state, &chunk, trace_pc, getter, obj.clone(), Vec::new(), false,
                    )? {
                        return Ok(completion);
                    }
                } else {
                    ensure_prototype_for_read(&obj, &key_str, program, heap);
                    let result = heap.learn_read(&obj, &key_str).unwrap_or_else(|| {
                        let mut cache = heap.getprop_cache.borrow_mut();
                        resolve_get_prop(&obj, &key_str, Some(&mut cache), heap)
                    });
                    state.stack.push(result);
                }
            }
            0x53 => {
                let key_idx = read_u8(code, pc) as usize;
                pc += 1;
                let obj = state.stack.pop().ok_or_else(underflow)?;
                let value = state.stack.pop().ok_or_else(underflow)?;
                if let Some(ConstEntry::String(key)) = constants.get(key_idx)
                    && (if state.define_next { heap.quick_add(&obj, key, &value) } else { heap.quick_write(&obj, key, &value) })
                {
                    state.define_next = false;
                    state.frames[frame_idx].pc = pc;
                    state.stack.push(value);
                    continue;
                }
                let key_str = match constants
                    .get(key_idx)
                    .ok_or(VmError::InvalidConstIndex(key_idx))?
                {
                    ConstEntry::String(s) => s.clone(),
                    ConstEntry::Int(n) => JsStr::from(n.to_string()),
                    _ => return Err(VmError::InvalidConstIndex(key_idx)),
                };
                state.frames[frame_idx].pc = pc;
                let define = std::mem::take(&mut state.define_next);
                if !define && crate::runtime::heap::refuses_function_write(heap, &obj, &key_str) {
                    // `name` and `length` of a function are read-only: strict code throws, sloppy ignores.
                    if chunk.is_strict {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            format!("Cannot assign to read only property '{key_str}' of function"),
                        );
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    state.stack.push(value);
                    continue;
                }
                if let Value::Object(id) = &obj
                    && let Some(step) = crate::runtime::builtins::typed_array::element_store(*id, &key_str, &value, heap)
                {
                    if let Some(completion) = drive_native(program, heap, &mut state, &chunk, trace_pc, step)? {
                        return Ok(completion);
                    }
                    continue;
                }
                match proxy_set(program, heap, &mut state, &chunk, trace_pc, &obj, &key_str, &value)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                if !define
                    && let Some(holder) = heap.setter_holder(&obj, &key_str)
                    && let Some((_, setter)) = heap.js_accessor(holder, &key_str)
                {
                    // An accessor without a setter: strict code throws.
                    if matches!(setter, Value::Undefined) && chunk.is_strict {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            format!("Cannot set property {key_str} of object which has only a getter"),
                        );
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    // The assignment's value is what was assigned, whatever the setter returns.
                    state.stack.push(value.clone());
                    if !matches!(setter, Value::Undefined)
                        && let Some(completion) = invoke_accessor(
                            program, heap, &mut state, &chunk, trace_pc, setter, obj.clone(), vec![value], true,
                        )?
                    {
                        return Ok(completion);
                    }
                } else {
                    match &obj {
                        Value::Object(id) => {
                            if needs_to_primitive(&value, heap)
                                && let Some(accessor) = heap.host_accessor(*id, &key_str)
                                && let Some(binding) = accessor.set
                            {
                                let step = crate::host::set_converting(binding, *id, value, heap);
                                if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            let before = heap.kind(*id);
                            if let Some(thrown) = set_object_property_with_arguments_mapping(
                                &mut state, &chunk, stack_base, num_locals, *id, &key_str, &value,
                                true, define, heap,
                            ) {
                                if let Some(completion) = propagate_call_throw(
                                    program, heap, &mut state, &chunk, trace_pc, thrown,
                                )? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            heap.learn_write(*id, &key_str, before);
                        }
                        Value::Array(id) => {
                            heap.getprop_cache.borrow_mut().invalidate(*id, true, &key_str);
                            heap.getprop_cache.borrow_mut().invalidate(*id, true, "length");
                            if &*key_str == "length" && !matches!(value, Value::Int(_) | Value::Number(_)) {
                                let step = crate::runtime::builtins::assign_length_step(obj.clone(), value.clone(), chunk.is_strict, heap);
                                if let Some(completion) = drive_native(program, heap, &mut state, &chunk, trace_pc, step)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            if let Some(thrown) = array_store_error(heap, *id, &key_str, &value, chunk.is_strict) {
                                if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            heap.set_array_prop(*id, &key_str, value.clone());
                        }
                        // Builtin constructors keep no own writable slots, so the
                        // store is refused: strict code throws (`Number.MAX_VALUE = 1`).
                        Value::Builtin(_) | Value::BoundFunction(_) | Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) if chunk.is_strict && !heap.exotic_store_allowed(&obj, &key_str) => {
                            let thrown = create_native_error(
                                heap,
                                "TypeError",
                                format!("Cannot assign to read only property '{key_str}' of object"),
                            );
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) | Value::BoundFunction(_) => {
                            heap.set_exotic_prop(&obj, &key_str, value.clone())
                        }
                        Value::Function(i) => {
                            ensure_prototype_for_read(&obj, &key_str, program, heap);
                            heap.set_function_prop(*i, &key_str, value.clone())
                        }
                        Value::DynamicFunction(i) => {
                            ensure_prototype_for_read(&obj, &key_str, program, heap);
                            heap.set_dynamic_function_prop(*i, &key_str, value.clone())
                        }
                        Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) | Value::BigInt(_) if chunk.is_strict => {
                            let thrown = primitive_store_error(heap, &key_str);
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        Value::Undefined | Value::Null => {
                            let thrown = nullish_store_error(heap, &obj, &key_str);
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        _ => {}
                    }
                    state.stack.push(value);
                }
            }
            0x54 => {
                let key = state.stack.pop().ok_or_else(underflow)?;
                let obj = state.stack.pop().ok_or_else(underflow)?;
                if let Value::String(key) = &key
                    && !key.has_lone()
                    && let Some(value) = heap.cached_read(&obj, key)
                {
                    state.frames[frame_idx].pc = pc;
                    state.stack.push(value);
                    continue;
                }
                let key_str = value_to_prop_key_with_heap(&key, heap);
                state.frames[frame_idx].pc = pc;
                match proxy_get(program, heap, &mut state, &chunk, trace_pc, &obj, &key_str)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                if matches!(obj, Value::Undefined | Value::Null) {
                    let thrown = create_native_error(
                        heap,
                        "TypeError",
                        format!("Cannot read properties of {} (reading '{}')", obj, key_str),
                    );
                    if let Some(completion) =
                        propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)?
                    {
                        return Ok(completion);
                    }
                    continue;
                }
                if let Value::Object(id) = &obj
                    && let Some(getter) = heap.host_accessor(*id, &key_str).map(|a| a.get)
                {
                    let read = match getter {
                        Some(binding) => crate::host::call_via_host(binding, &obj, &[], heap),
                        None => Ok(Value::Undefined),
                    };
                    match read {
                        Ok(value) => state.stack.push(value),
                        Err(thrown) => {
                            if let Some(completion) = propagate_call_throw(
                                program, heap, &mut state, &chunk, trace_pc, thrown,
                            )? {
                                return Ok(completion);
                            }
                            continue;
                        }
                    }
                } else if let Some(holder) = heap.property_holder(&obj)
                    && let Some((getter, _)) = heap.js_accessor(holder, &key_str)
                {
                    if matches!(getter, Value::Undefined) {
                        state.stack.push(Value::Undefined);
                    } else if let Some(completion) = invoke_accessor(
                        program, heap, &mut state, &chunk, trace_pc, getter, obj.clone(), Vec::new(), false,
                    )? {
                        return Ok(completion);
                    }
                } else if let Some(holder) = inherited_accessor_holder(heap, &obj, &key_str)
                    && let Some(getter) = heap.accessor_getter(holder, &key_str)
                {
                    if matches!(getter, Value::Undefined) {
                        state.stack.push(Value::Undefined);
                    } else if let Some(completion) = invoke_accessor(
                        program, heap, &mut state, &chunk, trace_pc, getter, obj.clone(), Vec::new(), false,
                    )? {
                        return Ok(completion);
                    }
                } else {
                    ensure_prototype_for_read(&obj, &key_str, program, heap);
                    // Few distinct names are worth caching; long or numeric ones rarely repeat.
                    let result = if matches!(obj, Value::Object(_)) && matches!(key, Value::String(_)) && key_str.len() <= 32 {
                        let mut cache = heap.getprop_cache.borrow_mut();
                        resolve_get_prop(&obj, &key_str, Some(&mut cache), heap)
                    } else {
                        resolve_get_prop(&obj, &key_str, None, heap)
                    };
                    state.stack.push(result);
                }
            }
            0x59 => {
                let at = state.stack.len().saturating_sub(2);
                let nullish = matches!(state.stack.get(at), Some(Value::Undefined | Value::Null));
                if nullish {
                    let base = state.stack[at].clone();
                    let thrown = create_native_error(heap, "TypeError", format!("Cannot read properties of {base}"));
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
                if state.stack.last().is_some_and(|key| !key.is_primitive() && needs_to_primitive(key, heap)) {
                    let key = state.stack.pop().ok_or_else(underflow)?;
                    state.frames[frame_idx].pc = pc;
                    let step = to_primitive_with(key, Hint::String, heap, Vec::new(), |_, primitive, _| NativeStep::Done(primitive));
                    if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                        return Ok(completion);
                    }
                }
            }
            0x55 => {
                let converted = state.key_converted.take() == Some((state.frames.len(), trace_pc));
                let (value, key) = if converted {
                    let key = state.stack.pop().ok_or_else(underflow)?;
                    (state.stack.pop().ok_or_else(underflow)?, key)
                } else {
                    let value = state.stack.pop().ok_or_else(underflow)?;
                    (value, state.stack.pop().ok_or_else(underflow)?)
                };
                let obj = state.stack.pop().ok_or_else(underflow)?;
                let key_str = value_to_prop_key_with_heap(&key, heap);
                state.frames[frame_idx].pc = pc;
                let define = std::mem::take(&mut state.define_next);
                if !define && crate::runtime::heap::refuses_function_write(heap, &obj, &key_str) {
                    // `name` and `length` of a function are read-only: strict code throws, sloppy ignores.
                    if chunk.is_strict {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            format!("Cannot assign to read only property '{key_str}' of function"),
                        );
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    state.stack.push(value);
                    continue;
                }
                if let Value::Object(id) = &obj
                    && let Some(step) = crate::runtime::builtins::typed_array::element_store(*id, &key_str, &value, heap)
                {
                    if let Some(completion) = drive_native(program, heap, &mut state, &chunk, trace_pc, step)? {
                        return Ok(completion);
                    }
                    continue;
                }
                match proxy_set(program, heap, &mut state, &chunk, trace_pc, &obj, &key_str, &value)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                if !define
                    && let Some(holder) = heap.setter_holder(&obj, &key_str)
                    && let Some((_, setter)) = heap.js_accessor(holder, &key_str)
                {
                    // An accessor without a setter: strict code throws.
                    if matches!(setter, Value::Undefined) && chunk.is_strict {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            format!("Cannot set property {key_str} of object which has only a getter"),
                        );
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    // The assignment's value is what was assigned, whatever the setter returns.
                    state.stack.push(value.clone());
                    if !matches!(setter, Value::Undefined)
                        && let Some(completion) = invoke_accessor(
                            program, heap, &mut state, &chunk, trace_pc, setter, obj.clone(), vec![value], true,
                        )?
                    {
                        return Ok(completion);
                    }
                } else {
                    match &obj {
                        Value::Object(id) => {
                            if needs_to_primitive(&value, heap)
                                && let Some(accessor) = heap.host_accessor(*id, &key_str)
                                && let Some(binding) = accessor.set
                            {
                                let step = crate::host::set_converting(binding, *id, value, heap);
                                if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            if let Some(thrown) = set_object_property_with_arguments_mapping(
                                &mut state, &chunk, stack_base, num_locals, *id, &key_str, &value,
                                false, define, heap,
                            ) {
                                if let Some(completion) = propagate_call_throw(
                                    program, heap, &mut state, &chunk, trace_pc, thrown,
                                )? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                        }
                        Value::Array(id) => {
                            heap.getprop_cache.borrow_mut().invalidate(*id, true, &key_str);
                            heap.getprop_cache.borrow_mut().invalidate(*id, true, "length");
                            if &*key_str == "length" && !matches!(value, Value::Int(_) | Value::Number(_)) {
                                let step = crate::runtime::builtins::assign_length_step(obj.clone(), value.clone(), chunk.is_strict, heap);
                                if let Some(completion) = drive_native(program, heap, &mut state, &chunk, trace_pc, step)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            if let Some(thrown) = array_store_error(heap, *id, &key_str, &value, chunk.is_strict) {
                                if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            heap.set_array_prop(*id, &key_str, value.clone());
                        }
                        // Builtin constructors keep no own writable slots, so the
                        // store is refused: strict code throws (`Number.MAX_VALUE = 1`).
                        Value::Builtin(_) | Value::BoundFunction(_) | Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) if chunk.is_strict && !heap.exotic_store_allowed(&obj, &key_str) => {
                            let thrown = create_native_error(
                                heap,
                                "TypeError",
                                format!("Cannot assign to read only property '{key_str}' of object"),
                            );
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) | Value::BoundFunction(_) => {
                            heap.set_exotic_prop(&obj, &key_str, value.clone())
                        }
                        Value::Function(i) => {
                            ensure_prototype_for_read(&obj, &key_str, program, heap);
                            heap.set_function_prop(*i, &key_str, value.clone())
                        }
                        Value::DynamicFunction(i) => {
                            ensure_prototype_for_read(&obj, &key_str, program, heap);
                            heap.set_dynamic_function_prop(*i, &key_str, value.clone())
                        }
                        Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) | Value::BigInt(_) if chunk.is_strict => {
                            let thrown = primitive_store_error(heap, &key_str);
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        Value::Undefined | Value::Null => {
                            let thrown = nullish_store_error(heap, &obj, &key_str);
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        _ => {}
                    }
                    state.stack.push(value);
                }
            }
            0x57 | 0x48 => {
                let key_idx = if op == 0x48 {
                    let v = read_u32(code, pc) as usize;
                    pc += 4;
                    v
                } else {
                    let v = read_u16(code, pc) as usize;
                    pc += 2;
                    v
                };
                let obj = state.stack.pop().ok_or_else(underflow)?;
                if let Some(ConstEntry::String(key)) = constants.get(key_idx)
                    && let Some(value) = heap.quick_read(&obj, key)
                {
                    state.frames[frame_idx].pc = pc;
                    state.stack.push(value);
                    continue;
                }
                let key_str = match constants
                    .get(key_idx)
                    .ok_or(VmError::InvalidConstIndex(key_idx))?
                {
                    ConstEntry::String(s) => s.clone(),
                    ConstEntry::Int(n) => JsStr::from(n.to_string()),
                    _ => return Err(VmError::InvalidConstIndex(key_idx)),
                };
                state.frames[frame_idx].pc = pc;
                match proxy_get(program, heap, &mut state, &chunk, trace_pc, &obj, &key_str)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                if matches!(obj, Value::Undefined | Value::Null) {
                    let thrown = create_native_error(
                        heap,
                        "TypeError",
                        format!("Cannot read properties of {} (reading '{}')", obj, key_str),
                    );
                    if let Some(completion) =
                        propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)?
                    {
                        return Ok(completion);
                    }
                    continue;
                }
                if let Value::Object(id) = &obj
                    && let Some(getter) = heap.host_accessor(*id, &key_str).map(|a| a.get)
                {
                    let read = match getter {
                        Some(binding) => crate::host::call_via_host(binding, &obj, &[], heap),
                        None => Ok(Value::Undefined),
                    };
                    match read {
                        Ok(value) => state.stack.push(value),
                        Err(thrown) => {
                            if let Some(completion) = propagate_call_throw(
                                program, heap, &mut state, &chunk, trace_pc, thrown,
                            )? {
                                return Ok(completion);
                            }
                            continue;
                        }
                    }
                } else if let Some(holder) = heap.property_holder(&obj)
                    && let Some((getter, _)) = heap.js_accessor(holder, &key_str)
                {
                    if matches!(getter, Value::Undefined) {
                        state.stack.push(Value::Undefined);
                    } else if let Some(completion) = invoke_accessor(
                        program, heap, &mut state, &chunk, trace_pc, getter, obj.clone(), Vec::new(), false,
                    )? {
                        return Ok(completion);
                    }
                } else {
                    ensure_prototype_for_read(&obj, &key_str, program, heap);
                    let result = heap.learn_read(&obj, &key_str).unwrap_or_else(|| {
                        let mut cache = heap.getprop_cache.borrow_mut();
                        resolve_get_prop(&obj, &key_str, Some(&mut cache), heap)
                    });
                    state.stack.push(result);
                }
            }
            0x58 | 0x49 => {
                let key_idx = if op == 0x49 {
                    let v = read_u32(code, pc) as usize;
                    pc += 4;
                    v
                } else {
                    let v = read_u16(code, pc) as usize;
                    pc += 2;
                    v
                };
                let obj = state.stack.pop().ok_or_else(underflow)?;
                let value = state.stack.pop().ok_or_else(underflow)?;
                if let Some(ConstEntry::String(key)) = constants.get(key_idx)
                    && (if state.define_next { heap.quick_add(&obj, key, &value) } else { heap.quick_write(&obj, key, &value) })
                {
                    state.define_next = false;
                    state.frames[frame_idx].pc = pc;
                    state.stack.push(value);
                    continue;
                }
                let key_str = match constants
                    .get(key_idx)
                    .ok_or(VmError::InvalidConstIndex(key_idx))?
                {
                    ConstEntry::String(s) => s.clone(),
                    ConstEntry::Int(n) => JsStr::from(n.to_string()),
                    _ => return Err(VmError::InvalidConstIndex(key_idx)),
                };
                state.frames[frame_idx].pc = pc;
                let define = std::mem::take(&mut state.define_next);
                if !define && crate::runtime::heap::refuses_function_write(heap, &obj, &key_str) {
                    // `name` and `length` of a function are read-only: strict code throws, sloppy ignores.
                    if chunk.is_strict {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            format!("Cannot assign to read only property '{key_str}' of function"),
                        );
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    state.stack.push(value);
                    continue;
                }
                if let Value::Object(id) = &obj
                    && let Some(step) = crate::runtime::builtins::typed_array::element_store(*id, &key_str, &value, heap)
                {
                    if let Some(completion) = drive_native(program, heap, &mut state, &chunk, trace_pc, step)? {
                        return Ok(completion);
                    }
                    continue;
                }
                match proxy_set(program, heap, &mut state, &chunk, trace_pc, &obj, &key_str, &value)? {
                    ProxyOutcome::NotProxy => {}
                    ProxyOutcome::Handled => continue,
                    ProxyOutcome::Finished(completion) => return Ok(completion),
                }
                if !define
                    && let Some(holder) = heap.setter_holder(&obj, &key_str)
                    && let Some((_, setter)) = heap.js_accessor(holder, &key_str)
                {
                    // An accessor without a setter: strict code throws.
                    if matches!(setter, Value::Undefined) && chunk.is_strict {
                        let thrown = create_native_error(
                            heap,
                            "TypeError",
                            format!("Cannot set property {key_str} of object which has only a getter"),
                        );
                        if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    // The assignment's value is what was assigned, whatever the setter returns.
                    state.stack.push(value.clone());
                    if !matches!(setter, Value::Undefined)
                        && let Some(completion) = invoke_accessor(
                            program, heap, &mut state, &chunk, trace_pc, setter, obj.clone(), vec![value], true,
                        )?
                    {
                        return Ok(completion);
                    }
                } else {
                    match &obj {
                        Value::Object(id) => {
                            if needs_to_primitive(&value, heap)
                                && let Some(accessor) = heap.host_accessor(*id, &key_str)
                                && let Some(binding) = accessor.set
                            {
                                let step = crate::host::set_converting(binding, *id, value, heap);
                                if let Some(completion) = drive_native(program, heap, &mut state, chunk, trace_pc, step)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            let before = heap.kind(*id);
                            if let Some(thrown) = set_object_property_with_arguments_mapping(
                                &mut state, &chunk, stack_base, num_locals, *id, &key_str, &value,
                                true, define, heap,
                            ) {
                                if let Some(completion) = propagate_call_throw(
                                    program, heap, &mut state, &chunk, trace_pc, thrown,
                                )? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            heap.learn_write(*id, &key_str, before);
                        }
                        Value::Array(id) => {
                            heap.getprop_cache.borrow_mut().invalidate(*id, true, &key_str);
                            heap.getprop_cache.borrow_mut().invalidate(*id, true, "length");
                            if &*key_str == "length" && !matches!(value, Value::Int(_) | Value::Number(_)) {
                                let step = crate::runtime::builtins::assign_length_step(obj.clone(), value.clone(), chunk.is_strict, heap);
                                if let Some(completion) = drive_native(program, heap, &mut state, &chunk, trace_pc, step)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            if let Some(thrown) = array_store_error(heap, *id, &key_str, &value, chunk.is_strict) {
                                if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                    return Ok(completion);
                                }
                                continue;
                            }
                            heap.set_array_prop(*id, &key_str, value.clone());
                        }
                        // Builtin constructors keep no own writable slots, so the
                        // store is refused: strict code throws (`Number.MAX_VALUE = 1`).
                        Value::Builtin(_) | Value::BoundFunction(_) | Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) if chunk.is_strict && !heap.exotic_store_allowed(&obj, &key_str) => {
                            let thrown = create_native_error(
                                heap,
                                "TypeError",
                                format!("Cannot assign to read only property '{key_str}' of object"),
                            );
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) | Value::BoundFunction(_) => {
                            heap.set_exotic_prop(&obj, &key_str, value.clone())
                        }
                        Value::Function(i) => {
                            ensure_prototype_for_read(&obj, &key_str, program, heap);
                            heap.set_function_prop(*i, &key_str, value.clone())
                        }
                        Value::DynamicFunction(i) => {
                            ensure_prototype_for_read(&obj, &key_str, program, heap);
                            heap.set_dynamic_function_prop(*i, &key_str, value.clone())
                        }
                        Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) | Value::BigInt(_) if chunk.is_strict => {
                            let thrown = primitive_store_error(heap, &key_str);
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        Value::Undefined | Value::Null => {
                            let thrown = nullish_store_error(heap, &obj, &key_str);
                            if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                                return Ok(completion);
                            }
                            continue;
                        }
                        _ => {}
                    }
                    state.stack.push(value);
                }
            }
            0x56 => {
                let proto = state.stack.pop().ok_or_else(underflow)?;
                let created = match &proto {
                    Value::Null => heap.alloc_object_with_prototype(None),
                    Value::Object(id) => heap.alloc_object_with_prototype(Some(*id)),
                    _ => heap.alloc_object(),
                };
                state.stack.push(Value::Object(created));
            }

            // ---- MakeGenerator ----
            // The parameters are bound: the generator goes to the caller, and waits.
            0x62 => {
                let frame = state.frames[frame_idx].clone();
                let gen_id = frame.generator_id.ok_or(VmError::InvalidOpcode(op))?;
                let operands = state.stack.split_off(frame.stack_base + frame.num_locals);
                let locals = state.stack.split_off(frame.stack_base);
                let function = heap.get_generator(gen_id).map(|gs| (gs.is_dynamic, gs.dyn_index));
                let prototype = function.and_then(|(dynamic, index)| heap.own_function_prototype(dynamic, index));
                if let Some(gs) = heap.get_generator_mut(gen_id) {
                    (gs.pc, gs.locals, gs.operand_stack) = (pc, locals, operands);
                    gs.status = crate::runtime::GeneratorStatus::NotStarted;
                    (gs.starting, gs.prototype) = (false, prototype);
                }
                state.frames.truncate(frame_idx);
                if frame.is_dynamic {
                    state.chunks_stack.pop();
                }
                let waiting = state.native_chains.remove(frame.id);
                if let Some(completion) = deliver_to_caller(program, heap, &mut state, frame.id, waiting, Value::Generator(gen_id))? {
                    return Ok(completion);
                }
                continue;
            }

            // ---- Yield ----
            0x60 => {
                let yielded = state.stack.pop().ok_or_else(underflow)?;
                let raw = std::mem::take(&mut state.yield_raw);
                if let Some(gen_id) = state.frames[frame_idx].generator_id {
                    let frame = &state.frames[frame_idx];
                    let stack_base = frame.stack_base;
                    let num_locals = frame.num_locals;
                    let mut stepping = false;
                    if let Some(gs) = heap.get_generator_mut(gen_id) {
                        gs.pc = pc;
                        gs.operand_stack.clear();
                        gs.operand_stack.extend(state.stack.drain((stack_base + num_locals).min(state.stack.len())..));
                        gs.locals.clear();
                        gs.locals.extend(state.stack.drain(stack_base.min(state.stack.len())..));
                        gs.status = crate::runtime::GeneratorStatus::Suspended;
                        stepping = std::mem::take(&mut gs.stepping);
                    }
                    let frame_id = state.frames[frame_idx].id;
                    let frame_dynamic = state.frames[frame_idx].is_dynamic;
                    state.frames.truncate(frame_idx);
                    // Only the generator's own slots go; the caller's operands stay.
                    state.stack.truncate(stack_base);
                    if frame_dynamic {
                        state.chunks_stack.pop();
                    }
                    if stepping {
                        if raw && matches!(yielded, Value::Object(_)) {
                            if let Some(gs) = heap.get_generator_mut(gen_id) {
                                gs.held = Some(yielded);
                            }
                            state.stack.extend([Value::Bool(false), Value::Bool(false)]);
                        } else {
                            state.stack.extend([yielded, Value::Bool(true)]);
                        }
                        continue;
                    }
                    if heap.get_generator(gen_id).is_some_and(|gs| gs.async_requests.is_some()) {
                        builtins::generator::settle_request(gen_id, heap, Ok(yielded), false);
                        let waiting = state.native_chains.remove(frame_id);
                        if let Some(completion) = deliver_to_caller(program, heap, &mut state, frame_id, waiting, Value::Undefined)? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    let result = match yielded {
                        Value::Object(_) if raw => yielded,
                        yielded => {
                            let result_obj = heap.alloc_object();
                            heap.set_prop(result_obj, "value", yielded);
                            heap.set_prop(result_obj, "done", Value::Bool(false));
                            Value::Object(result_obj)
                        }
                    };
                    if let Some(chain) = state.native_chains.remove(frame_id)
                        && let Some(caller) = state.frames.last()
                    {
                        let (caller_index, caller_dynamic, caller_pc) = (caller.chunk_index, caller.is_dynamic, caller.pc);
                        let caller_chunk = resolve_active_chunk(program, &state, caller_index, caller_dynamic)?;
                        if let Some(completion) = continue_chain(
                            program,
                            heap,
                            &mut state,
                            caller_chunk.as_chunk(),
                            caller_pc.saturating_sub(1),
                            chain,
                            Next::Value(result),
                        )? {
                            return Ok(completion);
                        }
                        continue;
                    }
                    state.stack.push(result);
                    continue;
                }
                state.stack.push(yielded);
            }

            0x73 => {
                let (taken, first) = (code[pc] as usize, read_u32(code, pc + 1) as usize);
                pc += 5;
                let from = state.stack.len().checked_sub(taken).ok_or_else(underflow)?;
                let names = constants.get(first..first + taken).ok_or(VmError::InvalidConstIndex(first))?;
                let names = names.iter().map(|name| match name {
                    ConstEntry::String(name) => name,
                    _ => unreachable!("a name"),
                });
                // SAFETY: the values are the operands on top, which the stack lets go of.
                let object = unsafe {
                    state.stack.set_len(from);
                    let values = state.stack.as_ptr().add(from);
                    heap.object_of(names, values, None)
                };
                state.stack.push(Value::Object(object));
            }
            0x71 | 0x72 => {
                let key_idx = read_u32(code, pc) as usize;
                pc += 4;
                let mode = if op == 0x71 {
                    pc += 1;
                    code[pc - 1]
                } else {
                    u8::MAX
                };
                let Some(ConstEntry::String(name)) = constants.get(key_idx) else {
                    return Err(VmError::InvalidConstIndex(key_idx));
                };
                state.frames[frame_idx].pc = pc;
                if let Err((kind, message)) = global_binding_op(heap, name, mode, &mut state.stack) {
                    let thrown = create_native_error(heap, kind, message);
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
            }
            0x70 => {
                if matches!(state.stack.last(), Some(Value::Uninit)) {
                    state.frames[frame_idx].pc = pc;
                    let thrown = create_native_error(heap, "ReferenceError", "Cannot access a binding before it is initialized".into());
                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, trace_pc, thrown)? {
                        return Ok(completion);
                    }
                    continue;
                }
            }

            // ---- SuperBase ----
            0x74 | 0x75 => {
                let home = state.stack.pop().ok_or_else(underflow)?;
                let base = builtins::class_members::super_base(&home, op == 0x75, heap);
                state.stack.push(base);
            }

            // ---- ResumeIsReturn ----
            0x6f => {
                let is_return = std::mem::take(&mut state.resume_return);
                state.stack.push(Value::Bool(is_return));
            }

            // ---- YieldResult ----
            0x61 => state.yield_raw = true,

            // ---- RenewBinding ----
            0x2d => {
                let slot = read_u16(code, pc) as usize;
                pc += 2;
                if slot < num_locals
                    && let Some(local) = state.stack.get_mut(stack_base + slot)
                {
                    *local = heap.local(local).clone();
                }
            }

            // ---- Await ----
            // An async function suspends until the awaited value settles;
            // outside one, a settled promise is unwrapped in place.
            0x63 => {
                let val = state.stack.pop().ok_or_else(underflow)?;
                if state.frames[frame_idx].is_async {
                    if let Some(completion) = suspend_async(program, heap, &mut state, frame_idx, pc, val)? {
                        return Ok(completion);
                    }
                    continue;
                }
                match val {
                    Value::Promise(promise_id) => {
                        let state_val = heap
                            .get_promise(promise_id)
                            .map(|p| p.state.clone())
                            .unwrap_or(crate::runtime::PromiseState::Pending);
                        match state_val {
                            crate::runtime::PromiseState::Fulfilled(v) => {
                                state.stack.push(v);
                            }
                            crate::runtime::PromiseState::Rejected(err) => {
                                let throw_pc = trace_pc;
                                if let Some((hpc, slot, is_fin)) = find_handler(&chunk, throw_pc) {
                                    state.throw_into_handler_slot(slot, err.clone(), is_fin, hpc, heap);
                                    pc = hpc;
                                } else {
                                    state.frames[frame_idx].pc = pc;
                                    if let Some(completion) = propagate_call_throw(program, heap, &mut state, &chunk, throw_pc, err)? {
                                        return Ok(completion);
                                    }
                                    continue;
                                }
                            }
                            crate::runtime::PromiseState::Pending => {
                                state.stack.push(Value::Undefined);
                            }
                        }
                    }
                    other => {
                        state.stack.push(other);
                    }
                }
            }

            _ => {
                eprintln!(
                    "debug invalid opcode: op=0x{op:02x} chunk={} pc={} trace_pc={} code_len={}",
                    chunk_index,
                    pc,
                    trace_pc,
                    code.len()
                );
                return Err(VmError::InvalidOpcode(op));
            }
        }
        // Invocation helpers can transfer control into a catch/finally handler.
        // Preserve that target instead of overwriting it with the next opcode.
        if frame_idx < state.frames.len() && state.frames[frame_idx].pc == frame_pc {
            state.frames[frame_idx].pc = pc;
        }
    }

    let result = state.stack.pop().unwrap_or(Value::Undefined);
    Ok(Completion::Normal(result))
}

fn propagate_call_throw(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    current_chunk: &BytecodeChunk,
    throw_pc: usize,
    thrown_value: Value,
) -> Result<Option<Completion>, VmError> {
    state.call_threw = true;
    state.key_converted = None;
    annotate_error(heap, &thrown_value, current_chunk, throw_pc, program, state);
    if let Some((handler_pc, slot, is_finally)) = find_handler(current_chunk, throw_pc) {
        state.throw_into_handler_slot(slot, thrown_value, is_finally, handler_pc, heap);
        return Ok(None);
    }

    let uncaught_value = thrown_value;
    loop {
        let popped_frame = state.frames.pop();
        if let Some(frame) = popped_frame.as_ref() {
            let waiting = state.native_chains.remove(frame.id);
            if let Some(gs) = frame.generator_id.and_then(|id| heap.get_generator_mut(id))
                && (gs.async_requests.is_none() || gs.starting)
            {
                gs.status = crate::runtime::GeneratorStatus::Completed;
            }
            if let Some(gen_id) = frame.generator_id
                && heap.get_generator(gen_id).is_some_and(|gs| gs.async_requests.is_some() && !gs.starting)
            {
                // An async generator's throw rejects the request it was running.
                if frame.is_dynamic {
                    state.chunks_stack.pop();
                }
                state.stack.truncate(frame.stack_base);
                builtins::generator::settle_request(gen_id, heap, Err(uncaught_value), true);
                return deliver_to_caller(program, heap, state, frame.id, waiting, Value::Undefined);
            }
            if frame.is_async {
                // An async function never throws to its caller: its promise rejects.
                if frame.is_dynamic {
                    state.chunks_stack.pop();
                }
                state.stack.truncate(frame.stack_base);
                let promise_id = finish_async(heap, frame);
                heap.reject_promise(promise_id, uncaught_value);
                return deliver_to_caller(program, heap, state, frame.id, waiting, Value::Promise(promise_id));
            }
            if let Some(chain) = waiting.filter(|chain| chain.iter().any(|link| link.catch.is_some()))
                && let Some(caller) = state.frames.last()
            {
                if frame.is_dynamic {
                    state.chunks_stack.pop();
                }
                state.stack.truncate(frame.stack_base);
                let (index, dynamic, pc) = (caller.chunk_index, caller.is_dynamic, caller.pc);
                let caller_chunk = resolve_active_chunk(program, state, index, dynamic)?;
                return continue_chain(program, heap, state, caller_chunk.as_chunk(), pc.saturating_sub(1), chain, Next::Thrown(uncaught_value));
            }
            if frame.is_dynamic {
                state.chunks_stack.pop();
            }
            state.stack.truncate(frame.stack_base);
        }

        if popped_frame.is_none() || state.frames.is_empty() {
            return Ok(Some(Completion::Throw(uncaught_value)));
        }

        let caller_index = state.frames.len() - 1;
        let (caller_chunk_index, caller_is_dynamic, caller_pc, stack_base, num_locals) = {
            let frame = &state.frames[caller_index];
            (
                frame.chunk_index,
                frame.is_dynamic,
                frame.pc,
                frame.stack_base,
                frame.num_locals,
            )
        };
        let caller_chunk =
            resolve_active_chunk(program, state, caller_chunk_index, caller_is_dynamic)?;

        if let Some((handler_pc, slot, is_finally)) =
            find_handler(caller_chunk.as_chunk(), caller_pc)
        {
            state.set_local_at(stack_base, num_locals, slot, uncaught_value.clone(), heap);
            state.frames[caller_index].rethrow_after_finally = is_finally;
            state.frames[caller_index].pc = handler_pc;
            return Ok(None);
        }
    }
}

/// Calls a script getter or setter for a property access. A getter's result
/// lands on the stack as the read's value; with `discard`, a setter's is dropped.
#[allow(clippy::too_many_arguments)]
fn invoke_accessor(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    call_pc: usize,
    function: Value,
    this_arg: Value,
    args: Vec<Value>,
    discard: bool,
) -> Result<Option<Completion>, VmError> {
    let (frames, stack) = (state.frames.len(), state.stack.len());
    let completion = handle_apply_invoke(program, heap, state, chunk, call_pc, function, this_arg, args, None)?;
    if discard {
        if state.frames.len() > frames {
            if let Some(frame) = state.frames.last() {
                state.discard_returns.insert(frame.id);
            }
        } else if state.stack.len() > stack {
            state.stack.pop();
        }
    }
    Ok(completion)
}

/// Performs a call requested by bytecode or a builtin. A builtin may answer
/// with a native continuation (see `native_call`): its follow-up calls run
/// here, or wait on the callee frame's return when the callee is script.
#[allow(clippy::too_many_arguments)]
fn handle_apply_invoke(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    current_chunk: &BytecodeChunk,
    call_pc: usize,
    callee: Value,
    this_arg: Value,
    args: Vec<Value>,
    new_object: Option<usize>,
) -> Result<Option<Completion>, VmError> {
    let mut chain: Vec<Link> = heap.take_native_then().into_iter().collect();
    let outcome = invoke_for_chain(program, heap, state, current_chunk, call_pc, callee, this_arg, args, new_object, &mut chain)?;
    finish_invoke(program, heap, state, current_chunk, call_pc, chain, outcome)
}

enum ChainCall {
    /// Nothing left for the chain to do now: the call completed the run,
    /// threw past the chain, or left a frame that resumes the chain.
    Finished(Option<Completion>),
    /// The call produced this value synchronously.
    Value(Value),
    /// The call threw this synchronously and the chain can catch it.
    Threw(Value),
}

/// What a chain continues with.
enum Next {
    Value(Value),
    Thrown(Value),
    Step(NativeStep),
}

#[allow(clippy::too_many_arguments)]
fn finish_invoke(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    current_chunk: &BytecodeChunk,
    call_pc: usize,
    chain: Vec<Link>,
    outcome: ChainCall,
) -> Result<Option<Completion>, VmError> {
    match outcome {
        ChainCall::Finished(completion) => Ok(completion),
        ChainCall::Value(value) => continue_chain(program, heap, state, current_chunk, call_pc, chain, Next::Value(value)),
        ChainCall::Threw(thrown) => continue_chain(program, heap, state, current_chunk, call_pc, chain, Next::Thrown(thrown)),
    }
}

#[allow(clippy::too_many_arguments)]
fn invoke_for_chain(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    current_chunk: &BytecodeChunk,
    call_pc: usize,
    callee: Value,
    this_arg: Value,
    args: Vec<Value>,
    new_object: Option<usize>,
    chain: &mut Vec<Link>,
) -> Result<ChainCall, VmError> {
    state.call_threw = false;
    let frames = state.frames.len();
    let outer_intercept = state.intercept_throws;
    state.intercept_throws = chain.iter().any(|link| link.catch.is_some());
    let completion =
        apply_invoke_once(program, heap, state, current_chunk, call_pc, callee, this_arg, args, new_object, chain);
    state.intercept_throws = outer_intercept;
    let completion = completion?;
    if let Some(thrown) = state.intercepted.take() {
        return Ok(ChainCall::Threw(thrown));
    }
    if chain.is_empty() {
        return Ok(ChainCall::Finished(completion));
    }
    if completion.is_some() || state.call_threw {
        chain.clear();
        return Ok(ChainCall::Finished(completion));
    }
    if state.frames.len() > frames {
        if let Some(frame) = state.frames.last() {
            state.native_chains.insert(frame.id, std::mem::take(chain));
        }
        return Ok(ChainCall::Finished(None));
    }
    Ok(ChainCall::Value(state.stack.pop().unwrap_or(Value::Undefined)))
}

/// Runs a chain on until it finishes (its result is pushed), waits on a
/// frame, or throws past every link that could catch.
#[allow(clippy::too_many_arguments)]
fn continue_chain(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    current_chunk: &BytecodeChunk,
    call_pc: usize,
    mut chain: Vec<Link>,
    mut next: Next,
) -> Result<Option<Completion>, VmError> {
    // Native continuations may write properties through the heap directly.
    loop {
        let step = match next {
            Next::Step(step) => step,
            Next::Value(value) => match chain.pop() {
                Some(link) => {
                    heap.enter_realm(link.realm);
                    link.pass(value, heap)
                }
                None => {
                    state.stack.push(value);
                    return Ok(None);
                }
            },
            Next::Thrown(thrown) => {
                // The innermost link that can catch takes it; links inside it are abandoned.
                match chain.iter().rposition(|link| link.catch.is_some()) {
                    Some(at) => {
                        chain.truncate(at + 1);
                        let link = chain.pop().expect("link at a valid position");
                        heap.enter_realm(link.realm);
                        link.recover(thrown, heap)
                    }
                    None => {
                        let thrown = normalize_builtin_throw_value(heap, thrown);
                        return propagate_call_throw(program, heap, state, current_chunk, call_pc, thrown);
                    }
                }
            }
        };
        let (callee, this_arg, args) = match step {
            NativeStep::Done(result) => {
                next = match crate::runtime::js_str::take_refusal() {
                    Some(message) => Next::Thrown(create_native_error(heap, "RangeError", message.to_string())),
                    None => Next::Value(result),
                };
                continue;
            }
            NativeStep::Throw(thrown) => {
                next = Next::Thrown(thrown);
                continue;
            }
            NativeStep::Call { callee, this_arg, args, then } => {
                chain.push(Link::once(then, None).of(heap.realm.number));
                (callee, this_arg, args)
            }
            NativeStep::Repeat { callee, this_arg, args, then } => {
                chain.push(Link::turns(then).of(heap.realm.number));
                (callee, this_arg, args)
            }
            NativeStep::Try { callee, this_arg, args, then, catch } => {
                chain.push(Link::once(then, Some(catch)).of(heap.realm.number));
                (callee, this_arg, args)
            }
            NativeStep::Frozen { callee, this_arg, args, state, then, catch } => {
                chain.push(Link { then: Then::Fixed(then), catch: catch.map(Catch::Fixed), state, realm: heap.realm.number });
                (callee, this_arg, args)
            }
        };
        let args = match state.call_compiled(program, heap, &callee, &this_arg, args) {
            Compiled::Value(result) => {
                next = Next::Value(result);
                continue;
            }
            Compiled::Entered { frame } => {
                state.native_chains.insert(frame, chain);
                return Ok(None);
            }
            Compiled::Refused(args) => args,
        };
        match invoke_for_chain(program, heap, state, current_chunk, call_pc, callee, this_arg, args, None, &mut chain)? {
            ChainCall::Finished(completion) => return Ok(completion),
            ChainCall::Value(result) => next = Next::Value(result),
            ChainCall::Threw(thrown) => next = Next::Thrown(thrown),
        }
    }
}

/// Gives an error object the source position it was thrown from, as
/// `lineNumber`/`columnNumber` and a `stack` line, unless it has one.
/// Frames a stack trace lists, innermost first.
const STACK_FRAME_LIMIT: usize = 30;

/// The name a function's source text gives it: `function f(`, `async function f(`
/// or a method's `f(`. Anonymous and arrow functions have none.
fn chunk_function_name(chunk: &BytecodeChunk) -> Option<String> {
    chunk.declared_name()
}

/// One V8-style frame line for a chunk at `pc`.
fn stack_frame_line(heap: &Heap, chunk: &BytecodeChunk, pc: usize) -> Option<String> {
    let (raw_line, column) = chunk.position_at(pc)?;
    let registered = chunk
        .source_span
        .as_ref()
        .and_then(|s| s.text.as_ref())
        .and_then(|t| heap.script_names_by_text.get(&(std::rc::Rc::as_ptr(t) as *const u8 as usize)));
    let name = chunk_function_name(chunk);
    // The classic-script wrapper's `main` is not the script's own function.
    if matches!(name.as_deref(), Some("main") | Some("__liora_script__")) && registered.is_none() {
        return None;
    }
    let (script, offset) = registered.cloned().unwrap_or_else(|| ("<anonymous>".to_string(), 0));
    // The lines the classic-script wrapper adds are not the script's own.
    let line = raw_line.saturating_sub(offset).max(1);
    let location = format!("{script}:{line}:{column}");
    Some(match name.as_deref() {
        Some("__liora_script__") | None => format!("    at {location}"),
        Some(name) => format!("    at {name} ({location})"),
    })
}

/// The current call stack, innermost first, from the throwing chunk at `pc` and
/// the frames beneath it.
fn stack_trace_lines(heap: &Heap, program: &Program, state: &RunState<'_>, chunk: &BytecodeChunk, pc: usize) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(line) = stack_frame_line(heap, chunk, pc) {
        lines.push(line);
    }
    for frame in state.frames.iter().rev().skip(1) {
        if lines.len() >= STACK_FRAME_LIMIT {
            break;
        }
        let Ok(active) = resolve_active_chunk(program, state, frame.chunk_index, frame.is_dynamic) else { continue };
        if let Some(line) = stack_frame_line(heap, active.as_chunk(), frame.pc) {
            lines.push(line);
        }
    }
    lines
}

fn annotate_error(heap: &mut Heap, thrown: &Value, chunk: &BytecodeChunk, pc: usize, program: &Program, state: &RunState<'_>) {
    // The position and the text are both the throwing chunk's own: a chunk and
    // the source of another script would give a position that names nothing.
    let Some((line, column)) = chunk.position_at(pc) else { return };
    heap.last_throw_script = chunk.source_span.as_ref().and_then(|s| s.text.as_ref()).map(|t| std::rc::Rc::as_ptr(t) as *const u8 as usize);
    let text = chunk.source_span.as_ref().and_then(|source| source.text.clone());
    let Value::Object(id) = thrown else {
        heap.last_throw_site = Some((line, column, text));
        let trace = stack_trace_lines(heap, program, state, chunk, pc);
        let shown = match thrown {
            Value::String(text) => text.to_string(),
            other => format!("{other:?}").into(),
        };
        heap.last_throw_stack = Some(format!("{shown}\n{}", trace.join("\n")));
        return;
    };
    let is_error = heap.is_error_object(*id);
    if is_error && heap.object_has_own_property(*id, "lineNumber") {
        // A rethrow keeps the first throw's position.
        return;
    }
    heap.last_throw_site = Some((line, column, text));
    if is_error {
        define_hidden(heap, *id, "lineNumber", Value::Int(line as i32));
        define_hidden(heap, *id, "columnNumber", Value::Int(column as i32));
    }
    let name = heap.get_prop(*id, "name");
    let message = heap.get_prop(*id, "message");
    let head = match (name, message) {
        (Value::String(name), Value::String(message)) if !message.is_empty() => format!("{name}: {message}"),
        (Value::String(name), _) => name.into(),
        _ => "Error".to_string(),
    };
    let frames = stack_trace_lines(heap, program, state, chunk, pc);
    let trace = if frames.is_empty() { format!("    at {line}:{column}") } else { frames.join("\n") };
    let stack = format!("{head}\n{trace}");
    heap.last_throw_stack = Some(stack.clone());
    if !is_error {
        return;
    }
    // One a builtin made knows no more than its own first line.
    let bare = !heap.object_has_own_property(*id, "stack") || matches!(heap.get_prop(*id, "stack"), Value::String(text) if *text == *head);
    if bare {
        define_hidden(heap, *id, "stack", Value::String(JsStr::from(stack)));
    }
}

/// Sets a property, which stays out of enumeration unless the object already had it.
fn define_hidden(heap: &mut Heap, id: usize, key: &str, value: Value) {
    if heap.object_has_own_property(id, key) {
        heap.set_prop(id, key, value);
    } else {
        heap.define_own_data(id, key, value, crate::runtime::heap::property_map::attr::HIDDEN);
    }
}

/// Runs a native step begun by an opcode: its result lands on the stack,
/// now or when the script it calls returns.
/// Where the key of a property instruction sits on the stack.
fn key_index(state: &RunState, op: u8) -> usize {
    state.stack.len() - if matches!(op, 0x54 | 0x29) { 1 } else { 2 }
}

/// Whether the key an instruction is about to use is an object whose conversion runs script.
#[inline(always)]
fn key_needs_conversion(state: &RunState, op: u8, pc: usize, heap: &Heap) -> bool {
    let len = state.stack.len();
    len >= 2 && !state.stack[len - if matches!(op, 0x54 | 0x29) { 1 } else { 2 }].is_primitive() && key_object_needs_conversion(state, op, pc, heap)
}

#[cold]
fn key_object_needs_conversion(state: &RunState, op: u8, pc: usize, heap: &Heap) -> bool {
    if state.key_converted == Some((state.frames.len(), pc)) {
        return false;
    }
    let at = key_index(state, op);
    let (key, base) = if op == 0x2c { (&state.stack[at], &state.stack[at + 1]) } else { (&state.stack[at], &state.stack[at - 1]) };
    let reads = if op == 0x2c { builtins::native_call::is_object(base) } else { !matches!(base, Value::Undefined | Value::Null) };
    reads && needs_to_primitive(key, heap)
}

fn drive_native(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    current_chunk: &BytecodeChunk,
    call_pc: usize,
    step: NativeStep,
) -> Result<Option<Completion>, VmError> {
    continue_chain(program, heap, state, current_chunk, call_pc, Vec::new(), Next::Step(step))
}

/// The error is made in the realm of the class.
fn class_call_error(heap: &mut Heap, callee: &Value) -> Value {
    let from = heap.enter_realm(heap.function_realm(callee));
    let thrown = create_native_error(heap, "TypeError", "Class constructor cannot be invoked without 'new'".into());
    heap.enter_realm(from);
    thrown
}

/// One call. A builtin's request to invoke something else is followed here;
/// when it parks a continuation, that joins `chain`.
#[allow(clippy::too_many_arguments)]
fn apply_invoke_once(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    current_chunk: &BytecodeChunk,
    call_pc: usize,
    mut callee: Value,
    mut this_arg: Value,
    mut args: Vec<Value>,
    mut new_object: Option<usize>,
    chain: &mut Vec<Link>,
) -> Result<Option<Completion>, VmError> {
    loop {
        if let Value::BoundFunction(bound) = &callee {
            let bound = std::rc::Rc::clone(bound);
            args.splice(0..0, bound.args.iter().cloned());
            if new_object.is_none() {
                this_arg = bound.this.clone();
            }
            callee = bound.target.clone();
            continue;
        }
        if new_object.is_none()
            && let Some(chunk) = state.enterable(program, heap, &callee)
        {
            if chunk.class_constructor && state.pending_new_target.is_none() {
                let thrown = class_call_error(heap, &callee);
                return propagate_call_throw(program, heap, state, current_chunk, call_pc, thrown);
            }
            let at = state.stack.len();
            state.stack.extend([Value::Undefined, callee]);
            state.stack.append(&mut args);
            state.enter(program, heap, at, this_arg, None);
            return Ok(None);
        }
        match &callee {
            Value::Builtin(builtin_id) => {
                let with_receiver = heap.builtin_takes_receiver(*builtin_id);
                if with_receiver {
                    state.stack.push(this_arg.clone());
                }
                for a in &args {
                    state.stack.push(a.clone());
                }
                let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                ctx.heap.constructing_builtin = state.takes_super_construct(*builtin_id, false, ctx.heap);
                let outcome = execute_builtin_in(state, chain, &mut ctx, *builtin_id, args.len() + usize::from(with_receiver));
                ctx.heap.constructing_builtin = false;
                match outcome {
                    Ok(BuiltinResult::Push(v)) => {
                        state.stack.push(v);
                        return Ok(None);
                    }
                    Ok(BuiltinResult::Throw(v)) => {
                        let thrown = normalize_builtin_throw_value(heap, v);
                        if state.intercept_throws {
                            state.intercepted = Some(thrown);
                            return Ok(None);
                        }
                        if let Some(completion) = propagate_call_throw(
                            program,
                            heap,
                            state,
                            current_chunk,
                            call_pc,
                            thrown,
                        )? {
                            return Ok(Some(completion));
                        }
                        return Ok(None);
                    }
                    Ok(BuiltinResult::Invoke {
                        callee: c,
                        this_arg: t,
                        args: a,
                        new_object: no,
                    }) => {
                        if let Some(link) = heap.take_native_then() {
                            chain.push(link);
                        }
                        callee = c;
                        this_arg = t;
                        args = a;
                        new_object = no;
                    }
                    Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                        if resume_generator(heap, state, gen_id, sent_value, throwing).is_err() {
                            state.stack.push(Value::Undefined);
                        }
                        return Ok(None);
                    }
                    Err(e) => return Err(e),
                }
            }
            Value::DynamicFunction(heap_idx) => {
                let callee_chunk = heap.ready_function(*heap_idx).ok_or(VmError::InvalidConstIndex(*heap_idx))?;
                if callee_chunk.class_constructor && new_object.is_none() && state.pending_new_target.is_none() {
                    let thrown = class_call_error(heap, &callee);
                return propagate_call_throw(program, heap, state, current_chunk, call_pc, thrown);
                }
                if callee_chunk.is_generator {
                    let gen_id = create_generator_state(
                        heap,
                        &callee_chunk,
                        *heap_idx,
                        true,
                        &args,
                        this_arg.clone(),
                    );
                    start_generator(heap, state, gen_id);
                    return Ok(None);
                }
                if !dynamic_chunk_has_captures(heap, *heap_idx, &callee_chunk)
                    && let Some(value) =
                        state
                            .tiering
                            .maybe_execute_dynamic(*heap_idx, &callee_chunk, &args)
                {
                    state.stack.push(value);
                    return Ok(None);
                }
                let chunk_is_async = callee_chunk.is_async;
                let callee_locals =
                    setup_dynamic_function_locals(&callee_chunk, &args, *heap_idx, heap);
                let num_locals = callee_locals.len();
                let stack_base = state.stack.len();
                state.stack.extend(callee_locals);
                state.place_captures(stack_base, num_locals, *heap_idx, heap);
                state.chunks_stack.push(callee_chunk);
                let frame_id = state.allocate_frame_id();
                state.frames.push(Frame {
                    id: frame_id,
                    chunk_index: state.chunks_stack.len() - 1,
                    is_dynamic: true,
                    pc: 0,
                    stack_base,
                    num_locals,
                    this_value: this_arg,
                    rethrow_after_finally: false,
                    new_object,
                    new_target: if new_object.is_some() { heap.pending_construct_target.take().unwrap_or_else(|| callee.clone()) } else { state.pending_new_target.take().unwrap_or(Value::Undefined) },
                    dynamic_function_id: Some(*heap_idx),
                    generator_id: None,
                    is_async: chunk_is_async,
                });
                return Ok(None);
            }
            Value::Function(func_idx) => {
                if let Some(callee_chunk) = program.chunks.get(*func_idx) {
                    if callee_chunk.class_constructor && new_object.is_none() && state.pending_new_target.is_none() {
                        let thrown = class_call_error(heap, &callee);
                return propagate_call_throw(program, heap, state, current_chunk, call_pc, thrown);
                    }
                    if callee_chunk.is_generator {
                        let gen_id = create_generator_state_static(
                            heap,
                            &program.shared_chunk(*func_idx),
                            *func_idx,
                            &args,
                            this_arg.clone(),
                        );
                        start_generator(heap, state, gen_id);
                        return Ok(None);
                    }

                    if let Some(value) = state.tiering.maybe_execute(
                            *func_idx,
                            callee_chunk,
                            &args,
                            &program.chunks,
                        )
                    {
                        state.stack.push(value);
                        return Ok(None);
                    }

                    let chunk_is_async = callee_chunk.is_async;
                    let mut callee_locals =
                        setup_static_function_locals(callee_chunk, &args, *func_idx, heap);
                    if callee_chunk
                        .captured_names
                        .iter()
                        .any(|captured_name| captured_name == "__super__")
                        && let Some(caller_frame) = state.frames.last()
                        && let Some(caller_super_slot) = current_chunk.slot_named("__super__")
                        && let Some(callee_super_slot) = callee_chunk.slot_named("__super__")
                    {
                        let caller_index = caller_frame.stack_base + caller_super_slot as usize;
                        if let Some(super_value) = state.stack.get(caller_index).cloned() {
                            let callee_slot = callee_super_slot as usize;
                            if callee_slot < callee_locals.len() {
                                callee_locals[callee_slot] = super_value;
                            }
                        }
                    }
                    let stack_base = state.stack.len();
                    state.stack.extend(callee_locals);
                    let frame_id = state.allocate_frame_id();
                    state.frames.push(Frame {
                        id: frame_id,
                        chunk_index: *func_idx,
                        is_dynamic: false,
                        pc: 0,
                        stack_base,
                        num_locals: state.stack.len() - stack_base,
                        this_value: this_arg,
                        rethrow_after_finally: false,
                        new_object,
                    new_target: if new_object.is_some() { heap.pending_construct_target.take().unwrap_or_else(|| callee.clone()) } else { state.pending_new_target.take().unwrap_or(Value::Undefined) },
                        dynamic_function_id: None,
                        generator_id: None,
                        is_async: chunk_is_async,
                    });
                    return Ok(None);
                }

                return Err(VmError::InvalidConstIndex(*func_idx));
                return Ok(None);
            }
            Value::BoundBuiltin(_append_target, builtin_id, bound_val) => {
                let mut call_args = Vec::with_capacity(args.len() + 1);
                call_args.push(bound_val.as_ref().clone());
                call_args.extend(std::mem::take(&mut args));
                for v in &call_args {
                    state.stack.push(v.clone());
                }
                let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                match execute_builtin_in(state, chain, &mut ctx, *builtin_id, call_args.len()) {
                    Ok(BuiltinResult::Push(v)) => {
                        state.stack.push(v);
                        return Ok(None);
                    }
                    Ok(BuiltinResult::Throw(v)) => {
                        let thrown = normalize_builtin_throw_value(heap, v);
                        if state.intercept_throws {
                            state.intercepted = Some(thrown);
                            return Ok(None);
                        }
                        if let Some(completion) = propagate_call_throw(
                            program,
                            heap,
                            state,
                            current_chunk,
                            call_pc,
                            thrown,
                        )? {
                            return Ok(Some(completion));
                        }
                        return Ok(None);
                    }
                    Ok(BuiltinResult::Invoke {
                        callee: c,
                        this_arg: t,
                        args: a,
                        new_object: no,
                    }) => {
                        if let Some(link) = heap.take_native_then() {
                            chain.push(link);
                        }
                        callee = c;
                        this_arg = t;
                        args = a;
                        new_object = no;
                    }
                    Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                        if resume_generator(heap, state, gen_id, sent_value, throwing).is_err() {
                            state.stack.push(Value::Undefined);
                        }
                        return Ok(None);
                    }
                    Err(e) => return Err(e),
                }
            }
            Value::Object(obj_id) => {
                if let Value::Builtin(builtin_id) = heap.get_prop(*obj_id, "__call__") {
                    let native = heap.host_function_binding(*obj_id).is_some() || heap.is_proxy_object(*obj_id);
                    if heap.host_function_binding(*obj_id).is_some() && new_object.is_some() {
                        let thrown = create_native_error(heap, "TypeError", "host function is not a constructor".into());
                        return propagate_call_throw(program, heap, state, current_chunk, call_pc, thrown);
                    }
                    if native { state.stack.push(Value::Object(*obj_id)); }
                    let with_receiver = native || heap.builtin_takes_receiver(builtin_id);
                    if with_receiver {
                        state.stack.push(this_arg.clone());
                    }
                    for a in &args {
                        state.stack.push(a.clone());
                    }
                    note_error_frames(heap, builtin_id, program, state, current_chunk, call_pc);
                    let mut ctx = builtins::BuiltinContext { heap, program: Some(program) };
                    // `new` on a builtin constructor: RegExp needs to know, since `RegExp(re)` may return `re`.
                    ctx.heap.constructing_builtin = new_object.is_some() || state.takes_super_construct(builtin_id, native, ctx.heap);
                    let outcome = execute_builtin_in(state, chain, &mut ctx, builtin_id, args.len() + usize::from(with_receiver) + usize::from(native));
                    ctx.heap.constructing_builtin = false;
                    match outcome {
                        Ok(BuiltinResult::Push(v)) => {
                            state.stack.push(v);
                            return Ok(None);
                        }
                        Ok(BuiltinResult::Throw(v)) => {
                            let thrown = normalize_builtin_throw_value(heap, v);
                            if state.intercept_throws {
                                state.intercepted = Some(thrown);
                                return Ok(None);
                            }
                            if let Some(completion) = propagate_call_throw(
                                program,
                                heap,
                                state,
                                current_chunk,
                                call_pc,
                                thrown,
                            )? {
                                return Ok(Some(completion));
                            }
                            return Ok(None);
                        }
                        Ok(BuiltinResult::Invoke {
                            callee: c,
                            this_arg: t,
                            args: a,
                            new_object: no,
                        }) => {
                            if let Some(link) = heap.take_native_then() {
                                chain.push(link);
                            }
                            callee = c;
                            this_arg = t;
                            args = a;
                            new_object = no;
                        }
                        Ok(BuiltinResult::ResumeGenerator { gen_id, sent_value, throwing }) => {
                            if resume_generator(heap, state, gen_id, sent_value, throwing).is_err() {
                                state.stack.push(Value::Undefined);
                            }
                            return Ok(None);
                        }
                        Err(e) => return Err(e),
                    }
                } else if heap.is_html_dda_object(*obj_id) {
                    state.stack.push(Value::Null);
                    return Ok(None);
                } else {
                    let thrown = create_native_error(
                        heap,
                        "TypeError",
                        named_not_callable(&current_chunk, call_pc, "callee is not a function (got object)"),
                    );
                    if let Some(completion) =
                        propagate_call_throw(program, heap, state, current_chunk, call_pc, thrown)?
                    {
                        return Ok(Some(completion));
                    }
                    return Ok(None);
                }
            }
            _ => {
                let thrown = create_native_error(
                    heap,
                    "TypeError",
                    not_callable_error(current_chunk, call_pc, &callee, &this_arg),
                );
                if let Some(completion) =
                    propagate_call_throw(program, heap, state, current_chunk, call_pc, thrown)?
                {
                    return Ok(Some(completion));
                }
                return Ok(None);
            }
        }
    }
}

fn create_generator_state_static(
    heap: &mut crate::runtime::Heap,
    chunk: &Rc<BytecodeChunk>,
    func_idx: usize,
    args: &[Value],
    this_value: Value,
) -> usize {
    let locals = setup_static_function_locals(chunk, args, func_idx, heap);
    let prototype = heap.own_function_prototype(false, func_idx);
    let gs = crate::runtime::GeneratorState {
        chunk: Rc::clone(chunk),
        is_dynamic: false,
        dyn_index: func_idx,
        pc: 0,
        locals,
        operand_stack: Vec::new(),
        status: crate::runtime::GeneratorStatus::NotStarted,
        this_value,
        async_promise: None,
        dynamic_function_id: None,
        async_requests: chunk.is_async.then(std::collections::VecDeque::new),
        busy: false,
        return_pending: false,
        starting: chunk.binds_first,
        stepping: false,
        midway: false,
        held: None,
        prototype,
    };
    heap.alloc_generator(gs)
}

fn create_generator_state(
    heap: &mut crate::runtime::Heap,
    chunk: &Rc<BytecodeChunk>,
    dyn_index: usize,
    is_dynamic: bool,
    args: &[Value],
    this_value: Value,
) -> usize {
    let mut locals = setup_dynamic_function_locals(chunk, args, dyn_index, heap);
    for (slot, cell) in heap.captures(dyn_index) {
        if slot < locals.len() {
            locals[slot] = Value::Cell(cell);
        }
    }
    let prototype = heap.own_function_prototype(is_dynamic, dyn_index);
    let gs = crate::runtime::GeneratorState {
        chunk: Rc::clone(chunk),
        is_dynamic,
        dyn_index,
        pc: 0,
        locals,
        operand_stack: Vec::new(),
        status: crate::runtime::GeneratorStatus::NotStarted,
        this_value,
        async_promise: None,
        // Its frames work on the closure's captured variables.
        dynamic_function_id: is_dynamic.then_some(dyn_index),
        async_requests: chunk.is_async.then(std::collections::VecDeque::new),
        busy: false,
        return_pending: false,
        starting: chunk.binds_first,
        stepping: false,
        midway: false,
        held: None,
        prototype,
    };
    heap.alloc_generator(gs)
}

/// Gives the caller a generator just made, after its parameters are bound.
fn start_generator(heap: &mut Heap, state: &mut RunState, gen_id: usize) {
    if heap.get_generator(gen_id).is_some_and(|gs| gs.starting) {
        let _ = resume_generator(heap, state, gen_id, Value::Undefined, false);
    } else {
        state.stack.push(Value::Generator(gen_id));
    }
}

fn resume_generator(
    heap: &mut crate::runtime::Heap,
    state: &mut RunState,
    gen_id: usize,
    sent_value: Value,
    throwing: bool,
) -> Result<Option<Value>, ()> {
    let Some(gs) = heap.get_generator_mut(gen_id) else {
        return Err(());
    };
    let returning = std::mem::take(&mut gs.return_pending);
    gs.stepping = false;
    if let Some(held) = gs.held.take() {
        state.stack.push(held);
        return Ok(None);
    }
    if matches!(gs.status, crate::runtime::GeneratorStatus::Running) {
        state.pending_throw = Some(create_native_error(heap, "TypeError", "Generator is already running".to_string()));
        return Ok(None);
    }
    state.resume_return = returning;
    if throwing && !matches!(gs.status, crate::runtime::GeneratorStatus::Suspended) {
        // Nothing to throw into: the throw goes to the caller.
        gs.status = crate::runtime::GeneratorStatus::Completed;
        state.pending_throw = Some(sent_value);
        return Ok(None);
    }
    match gs.status {
        crate::runtime::GeneratorStatus::Completed | crate::runtime::GeneratorStatus::Running => {
            // A finished generator answers `{ value: undefined, done: true }` at once.
            let done_obj = heap.alloc_object();
            heap.set_prop(done_obj, "value", Value::Undefined);
            heap.set_prop(done_obj, "done", Value::Bool(true));
            state.stack.push(Value::Object(done_obj));
            return Ok(None);
        }
        crate::runtime::GeneratorStatus::NotStarted
        | crate::runtime::GeneratorStatus::Suspended => {
            let stack_base = state.stack.len();
            let num_locals = gs.locals.len();
            state.stack.append(&mut gs.locals);
            state.stack.append(&mut gs.operand_stack);
            if throwing {
                state.pending_throw = Some(sent_value);
            } else if !std::mem::take(&mut gs.midway) && matches!(gs.status, crate::runtime::GeneratorStatus::Suspended) {
                state.stack.push(sent_value);
            }
            let is_async = !gs.starting && (gs.async_promise.is_some() || gs.async_requests.is_some());
            gs.status = crate::runtime::GeneratorStatus::Running;
            if gs.is_dynamic {
                state.chunks_stack.push(Rc::clone(&gs.chunk));
                let frame_id = state.allocate_frame_id();
                state.frames.push(Frame {
                    id: frame_id,
                    chunk_index: state.chunks_stack.len() - 1,
                    is_dynamic: true,
                    pc: gs.pc,
                    stack_base,
                    num_locals,
                    this_value: gs.this_value.clone(),
                    rethrow_after_finally: false,
                    new_object: None,
                    new_target: Value::Undefined,
                    dynamic_function_id: gs.dynamic_function_id,
                    generator_id: Some(gen_id),
                    is_async,
                });
            } else {
                let frame_id = state.allocate_frame_id();
                state.frames.push(Frame {
                    id: frame_id,
                    chunk_index: gs.dyn_index,
                    is_dynamic: false,
                    pc: gs.pc,
                    stack_base,
                    num_locals,
                    this_value: gs.this_value.clone(),
                    rethrow_after_finally: false,
                    new_object: None,
                    new_target: Value::Undefined,
                    dynamic_function_id: gs.dynamic_function_id,
                    generator_id: Some(gen_id),
                    is_async,
                });
            }
        }
    }
    Ok(None)
}

/// The promise an async function's frame settles when it completes; the
/// coroutine, if it ever awaited, is done.
fn finish_async(heap: &mut Heap, frame: &Frame) -> usize {
    let awaited = frame.generator_id.and_then(|id| heap.get_generator_mut(id)).map(|gs| {
        gs.status = crate::runtime::GeneratorStatus::Completed;
        gs.async_promise
    });
    match awaited.flatten() {
        Some(promise) => promise,
        None => heap.alloc_promise(crate::runtime::PromiseState::Pending),
    }
}

/// `await value` in an async function: the frame is saved as a coroutine
/// that the settling of `value` resumes, and the caller gets the function's
/// promise.
fn suspend_async(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    frame_idx: usize,
    resume_pc: usize,
    value: Value,
) -> Result<Option<Completion>, VmError> {
    let frame = state.frames[frame_idx].clone();
    let gen_id = match frame.generator_id {
        Some(id) => id,
        None => {
            let chunk = if frame.is_dynamic {
                state.chunks_stack.get(frame.chunk_index).cloned().ok_or(VmError::InvalidConstIndex(frame.chunk_index))?
            } else {
                program.shared_chunk(frame.chunk_index)
            };
            let promise = heap.alloc_promise(crate::runtime::PromiseState::Pending);
            heap.alloc_generator(crate::runtime::GeneratorState {
                chunk,
                is_dynamic: frame.is_dynamic,
                dyn_index: frame.chunk_index,
                pc: 0,
                locals: Vec::new(),
                operand_stack: Vec::new(),
                status: crate::runtime::GeneratorStatus::Suspended,
                this_value: frame.this_value.clone(),
                async_promise: Some(promise),
                dynamic_function_id: frame.dynamic_function_id,
                async_requests: None,
                busy: false,
                return_pending: false,
                starting: false,
                stepping: false,
                midway: false,
                held: None,
                prototype: None,
            })
        }
    };
    let top = frame.stack_base + frame.num_locals;
    let locals = state.stack.get(frame.stack_base..top).unwrap_or(&[]).to_vec();
    let operands = state.stack.get(top..).unwrap_or(&[]).to_vec();
    let promise = match heap.get_generator_mut(gen_id) {
        Some(gs) => {
            gs.pc = resume_pc;
            gs.locals = locals;
            gs.operand_stack = operands;
            gs.status = crate::runtime::GeneratorStatus::Suspended;
            gs.async_promise
        }
        None => None,
    };
    let awaited = heap.promise_resolve(value);
    let resume = |kind| crate::runtime::Reaction { kind, handler: Value::Undefined, capability: None, resume: Some(gen_id) };
    heap.subscribe(awaited, resume(crate::runtime::ReactionKind::Fulfill), resume(crate::runtime::ReactionKind::Reject));
    state.frames.truncate(frame_idx);
    if frame.is_dynamic {
        state.chunks_stack.pop();
    }
    state.stack.truncate(frame.stack_base);
    let waiting = state.native_chains.remove(frame.id);
    // An async generator's caller (the request that resumed it) needs no value.
    let result = promise.map(Value::Promise).unwrap_or(Value::Undefined);
    deliver_to_caller(program, heap, state, frame.id, waiting, result)
}

/// Hands a finished (or suspended) frame's result to whoever called it: the
/// native chain waiting on it, or the caller's operand stack.
fn deliver_to_caller(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    frame_id: usize,
    waiting: Option<Vec<Link>>,
    result: Value,
) -> Result<Option<Completion>, VmError> {
    let Some(caller) = state.frames.last() else {
        return Ok(Some(Completion::Return(result)));
    };
    if let Some(chain) = waiting {
        let (index, dynamic, pc) = (caller.chunk_index, caller.is_dynamic, caller.pc);
        let caller_chunk = resolve_active_chunk(program, state, index, dynamic)?;
        return continue_chain(program, heap, state, caller_chunk.as_chunk(), pc.saturating_sub(1), chain, Next::Value(result));
    }
    if !state.discard_returns.remove(&frame_id) {
        state.stack.push(result);
    }
    Ok(None)
}

/// Returns (handler_pc, catch_slot, is_finally).
#[inline]
fn find_handler(chunk: &BytecodeChunk, throw_pc: usize) -> Option<(usize, usize, bool)> {
    chunk
        .handlers
        .iter()
        .find(|h| (h.try_start as usize) <= throw_pc && throw_pc < (h.try_end as usize))
        .map(|h| (h.handler_pc as usize, h.catch_slot as usize, h.is_finally))
}

impl ConstEntry {
    fn to_value(&self) -> Value {
        match self {
            ConstEntry::Bool(b) => Value::Bool(*b),
            ConstEntry::Int(n) => i32::try_from(*n).map(Value::Int).unwrap_or(Value::Number(*n as f64)),
            ConstEntry::Float(n) => Value::Number(*n),
            ConstEntry::BigInt(s) => Value::BigInt(s.as_str().into()),
            ConstEntry::String(s) => Value::String(s.clone()),
            ConstEntry::Null => Value::Null,
            ConstEntry::Undefined => Value::Undefined,
            ConstEntry::Function(i) => Value::Function(*i),
            ConstEntry::DynamicFunction(i) => Value::DynamicFunction(*i),
            ConstEntry::Uninit => Value::Uninit,
            ConstEntry::Global(_) | ConstEntry::Code(_) => Value::Undefined,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thrown_plain_object_is_left_as_it_was() {
        let (printed, _) = crate::realm::probe::run("try { throw { n: 1 }; } catch (e) { return JSON.stringify(e) + Object.keys(e); }");
        assert_eq!(printed, "{\"n\":1}n");
    }

    #[test]
    fn a_computed_member_replaces_an_accessor_of_the_literal() {
        let (printed, _) = crate::realm::probe::run("const o = { get x() { return 1; }, ['x']: null }; const d = Object.getOwnPropertyDescriptor(o, 'x'); return String(d.value) + d.writable + d.enumerable + d.configurable;");
        assert_eq!(printed, "nulltruetruetrue");
    }

    #[test]
    fn an_error_keeps_its_position_out_of_enumeration() {
        let (printed, _) = crate::realm::probe::run("try { throw new Error('x'); } catch (e) { return Object.keys(e).includes('lineNumber') + Object.keys(e).includes('columnNumber') + typeof e.lineNumber; }");
        assert_eq!(printed, "0number");
    }

    #[test]
    fn nested_calls_of_compiled_code_unwind_like_frames() {
        let (printed, _) = crate::realm::probe::run(
            "const out = [];
            function deep(n) { return n === 0 ? 0 : 1 + deep(n - 1); }
            out.push(deep(5000));
            let depth = 0;
            function endless() { depth++; return endless() + 1; }
            try { endless(); } catch (e) { out.push(e.name, depth > 1000); }
            function fail(n) { if (n === 0) throw new Error('x'); return fail(n - 1) + 1; }
            let caught = 0;
            for (let i = 0; i < 500; i++) { try { fail(i % 150); } catch (e) { caught += e.message === 'x'; } }
            let left = 0;
            function leave(n) { try { if (n === 0) throw 1; return leave(n - 1); } finally { left++; } }
            for (let i = 0; i < 100; i++) { try { leave(20); } catch {} }
            out.push(caught, left);
            return out.join();",
        );
        assert_eq!(printed, "5000,RangeError,true,500,2100");
    }

    #[test]
    fn callbacks_in_compiled_code_throw_nest_and_leave() {
        let (printed, _) = crate::realm::probe::run(
            "const all = Array.from({ length: 1200 }, (_, i) => i), out = [];
            try { all.forEach(x => { if (x === 1100) throw new Error('stop' + x); }); } catch (e) { out.push(e.message); }
            try { all.map(x => x === 1100 ? null.f : x); } catch (e) { out.push(e.name); }
            try { all.slice().sort((a, b) => { if (a === 700) throw 7; return a - b; }); } catch (e) { out.push(e); }
            let parsed = 0;
            for (let i = 0; i < 1200; i++) {
                try { [0, 1].forEach(x => { if (i > 1000 && x) JSON.parse('{'); }); } catch (e) { parsed += e instanceof SyntaxError; }
            }
            let depth = 0;
            function endless() { depth++; return [1].map(endless); }
            try { endless(); } catch (e) { out.push(e.name, depth > 500); }
            let left = 0;
            all.forEach(x => { try { if (x % 2) throw x; left++; } catch { left += 2; } finally { left += 3; } });
            out.push(parsed, left, all.map(x => () => x)[1000](), all.map(function (x) { return this.k + x; }, { k: 5 })[1199]);
            const sorted = all.slice().sort((a, b) => (b % 7) - (a % 7) || a - b);
            out.push(sorted[0], sorted[1199]);
            return out.join();",
        );
        assert_eq!(printed, "stop1100,TypeError,7,RangeError,true,199,5400,1000,1204,6,1197");
    }

    #[test]
    fn compiled_calls_pass_receiver_target_and_arguments() {
        let (printed, _) = crate::realm::probe::run(
            "class A { constructor(x) { this.x = x; if (x < 0) return { neg: 1 }; } m(y) { return new A(this.x + y); } }
            class B extends A { constructor(x) { super(x * 2); this.own = new.target === B; } }
            function target() { return new.target === undefined; }
            function few(a, b, c) { return [a, b, c].length + (c === undefined); }
            function none() { return 7; }
            function shared(n) { let s = n; const f = () => s++; f(); f(); return s; }
            let o = new A(1), sum = 0, right = 0;
            for (let i = 0; i < 1500; i++) {
                o = o.m(1);
                const b = new B(i);
                right += b.x === i * 2 && b.own && target() && !(new target() === true);
                sum += few(i) + none(1, 's', {}) + shared(i) - i;
            }
            return [o.x, o instanceof A, JSON.stringify(new A(-1)), right, sum].join();",
        );
        assert_eq!(printed, "1501,true,{\"neg\":1},1500,19500");
    }

    #[test]
    fn step_limits_cover_initialization_and_all_public_wrappers() {
        let chunk = BytecodeChunk {
            code: Box::new([Opcode::PushConst as u8, 0, Opcode::Return as u8]),
            constants: Box::new([ConstEntry::Int(42)]),
            num_locals: 0,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let program = Program {
            chunks: std::rc::Rc::new(crate::vm::ChunkTable::from(vec![chunk])),
            entry: 0,
            init_entry: Some(0),
            global_funcs: vec![],
            nested: None,
        };
        assert!(matches!(
            interpret_program_with_limit(&program, false, Some(3)),
            Err(VmError::StepLimitExceeded)
        ));
        assert!(matches!(
            interpret_program_with_limit(&program, false, Some(4)),
            Ok(Completion::Return(Value::Int(42)))
        ));
        let (result, _) =
            interpret_program_with_limit_and_cancel(&program, false, Some(0), None, false, false);
        assert!(matches!(result, Err(VmError::StepLimitExceeded)));
        // A budget must also prevent tiered JIT from bypassing accounting.
        let (result, _, _) = interpret_program_with_limit_and_cancel_and_stats(
            &program,
            false,
            Some(3),
            None,
            false,
            false,
            true,
            false,
        );
        assert!(matches!(result, Err(VmError::StepLimitExceeded)));
        let error = crate::driver::Driver::run_with_step_limit(
            "function main() { var n = 0; while (true) n++; }",
            100,
        )
        .expect_err("driver forwards budget");
        assert!(error.to_string().contains("instruction limit exceeded"));
    }

    #[test]
    fn interpret_push_return() {
        let chunk = BytecodeChunk {
            code: Box::new([Opcode::PushConst as u8, 0, Opcode::Return as u8]),
            constants: Box::new([ConstEntry::Int(42)]),
            num_locals: 0,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let result = interpret(&chunk).expect("interpret");
        if let Completion::Return(Value::Int(42)) = result {
        } else {
            panic!("expected Return(42), got {:?}", result);
        }
    }

    #[test]
    fn interpret_add() {
        let chunk = BytecodeChunk {
            code: Box::new([
                Opcode::PushConst as u8,
                0,
                Opcode::PushConst as u8,
                1,
                Opcode::Add as u8,
                Opcode::Return as u8,
            ]),
            constants: Box::new([ConstEntry::Int(1), ConstEntry::Int(2)]),
            num_locals: 0,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let result = interpret(&chunk).expect("interpret");
        if let Completion::Return(v) = result {
            assert_eq!(v.to_i64(), 3);
        } else {
            panic!("expected Return(3), got {:?}", result);
        }
    }

    #[test]
    fn index_write_after_length_read_updates_length() {
        let result = crate::driver::Driver::run(
            "function main() { var a = ['x']; var n = a.length; a[1] = 'y'; a[a.length] = 'z'; return a.length * 10 + n; }",
        )
        .expect("run");
        assert_eq!(result, 31);
    }

    #[test]
    fn length_assignment_grows_and_shrinks_arrays() {
        let result = crate::driver::Driver::run(
            "function main() { var u = [1]; u.length = 3; var grown = u.length; u.length = 2; return grown * 10 + u.length; }",
        )
        .expect("run");
        assert_eq!(result, 32);
    }

    #[test]
    fn interpret_strict_eq_int_number() {
        let result = crate::driver::Driver::run("function main() { return (1 === 1.0) ? 1 : 0; }")
            .expect("run");
        assert_eq!(result, 1, "1 === 1.0 should be true");
    }

    #[test]
    fn interpret_div_by_zero() {
        let result = crate::driver::Driver::run(
            "function main() { let a = 1/0; let b = -1/0; return (a > 1e9 && b < -1e9) ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "1/0=Infinity, -1/0=-Infinity");
    }

    #[test]
    fn interpret_object_prop() {
        let chunk = BytecodeChunk {
            code: Box::new([
                Opcode::NewObject as u8,
                Opcode::Dup as u8,
                Opcode::PushConst as u8,
                0,
                Opcode::Swap as u8,
                Opcode::SetProp as u8,
                1,
                Opcode::Pop as u8,
                Opcode::GetProp as u8,
                1,
                Opcode::Return as u8,
            ]),
            constants: Box::new([ConstEntry::Int(42), ConstEntry::String("x".into())]),
            num_locals: 0,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let result = interpret(&chunk).expect("interpret");
        if let Completion::Return(v) = result {
            assert_eq!(v.to_i64(), 42);
        } else {
            panic!("expected Return(42), got {:?}", result);
        }
    }

    #[test]
    fn interpret_prop_assignment_via_store_load() {
        let chunk = BytecodeChunk {
            code: Box::new([
                Opcode::NewObject as u8,
                Opcode::StoreLocal as u8,
                0,
                Opcode::LoadLocal as u8,
                0,
                Opcode::PushConst as u8,
                0,
                Opcode::Swap as u8,
                Opcode::SetProp as u8,
                1,
                Opcode::LoadLocal as u8,
                0,
                Opcode::GetProp as u8,
                2,
                Opcode::Return as u8,
            ]),
            constants: Box::new([
                ConstEntry::Int(42),
                ConstEntry::String("x".into()),
                ConstEntry::String("x".into()),
            ]),
            num_locals: 1,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let result = interpret(&chunk).expect("interpret");
        if let Completion::Return(v) = result {
            assert_eq!(
                v.to_i64(),
                42,
                "StoreLocal/LoadLocal + SetProp should mutate"
            );
        } else {
            panic!("expected Return(42), got {:?}", result);
        }
    }

    #[test]
    fn interpret_load_store_local16() {
        let chunk = BytecodeChunk {
            code: Box::new([
                Opcode::PushConst as u8,
                0,
                Opcode::StoreLocal16 as u8,
                4,
                1,
                Opcode::LoadLocal16 as u8,
                4,
                1,
                Opcode::Return as u8,
            ]),
            constants: Box::new([ConstEntry::Int(42)]),
            num_locals: 300,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let result = interpret(&chunk).expect("interpret");
        if let Completion::Return(v) = result {
            assert_eq!(v.to_i64(), 42);
        } else {
            panic!("expected Return(42), got {:?}", result);
        }
    }

    #[test]
    fn interpret_array_length() {
        let chunk = BytecodeChunk {
            code: Box::new([
                Opcode::NewArray as u8,
                Opcode::Dup as u8,
                Opcode::PushConst as u8,
                0,
                Opcode::Swap as u8,
                Opcode::SetProp as u8,
                1,
                Opcode::Pop as u8,
                Opcode::Dup as u8,
                Opcode::PushConst as u8,
                2,
                Opcode::Swap as u8,
                Opcode::SetProp as u8,
                3,
                Opcode::Pop as u8,
                Opcode::GetProp as u8,
                4,
                Opcode::Return as u8,
            ]),
            constants: Box::new([
                ConstEntry::Int(10),
                ConstEntry::String("0".into()),
                ConstEntry::Int(20),
                ConstEntry::String("1".into()),
                ConstEntry::String("length".into()),
            ]),
            num_locals: 0,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let result = interpret(&chunk).expect("interpret");
        if let Completion::Return(v) = result {
            assert_eq!(v.to_i64(), 2);
        } else {
            panic!("expected Return(2) for array length, got {:?}", result);
        }
    }

    #[test]
    fn interpret_invalid_jump_target_errors() {
        let chunk = BytecodeChunk {
            code: Box::new([Opcode::Jump as u8, 0xfc, 0xff]),
            constants: Box::new([]),
            num_locals: 0,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let err = interpret(&chunk).expect_err("invalid jump should error");
        assert!(matches!(err, VmError::InvalidJumpTarget { .. }));
    }

    #[test]
    fn interpret_jump_past_chunk_errors() {
        let chunk = BytecodeChunk {
            code: Box::new([Opcode::Jump as u8, 0x05, 0x00]),
            constants: Box::new([]),
            num_locals: 0,
            param_slots: u32::MAX,
            ..Default::default()
        };
        let err = interpret(&chunk).expect_err("forward out-of-range jump should error");
        assert!(matches!(err, VmError::InvalidJumpTarget { .. }));
    }

    #[test]
    fn interpret_dynamic_function_repeated_calls() {
        let result = crate::driver::Driver::run(
            "function main() { var x = 5; var f = function() { return x + 1; }; return f() + f(); }",
        )
        .expect("run");
        assert_eq!(result, 12);
    }

    #[test]
    fn interpret_dynamic_constructor_call() {
        let result = crate::driver::Driver::run(
            "function main() { var C = function() { this.x = 7; }; var o = new C(); return o.x; }",
        )
        .expect("run");
        assert_eq!(result, 7);
    }

    #[test]
    fn interpret_constructor_argument_sets_instance_property() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { function C(message) { this.message = message; } var o = new C('x'); return o.message; }",
        )
        .expect("run");
        assert_eq!(result, "x");
    }

    #[test]
    fn interpret_infinite_loop_detected() {
        let result = crate::driver::Driver::run_with_loop_detection(
            "function main() { while (true) {} return 0; }",
            true,
            false,
        );
        let err = result.expect_err("infinite loop should error when detection enabled");
        assert!(
            err.to_string().contains("infinite loop detected"),
            "expected infinite loop detection, got: {}",
            err
        );
    }

    #[test]
    fn interpret_finite_loop_with_detection_enabled() {
        let result = crate::driver::Driver::run_with_loop_detection(
            "function main() { let i = 0; while (i < 5000) { i = i + 1; } return i; }",
            true,
            false,
        )
        .expect("finite loop should complete");
        assert_eq!(result, 5000);
    }

    #[test]
    fn interpret_new_nested_bound_function_ignores_bound_this() {
        let result = crate::driver::Driver::run(
            "function main() { function C() { this.v = 7; } var b1 = C.bind({ v: 1 }); var b2 = b1.bind({ v: 2 }); var o = new b2(); return o.v; }",
        )
        .expect("run");
        assert_eq!(result, 7);
    }

    #[test]
    fn interpret_new_bound_builtin_constructor() {
        let result = crate::driver::Driver::run(
            "function main() { var BoundArray = Array.bind(null); var arr = new BoundArray(2); return arr.length; }",
        )
        .expect("run");
        assert_eq!(result, 2);
    }
}

/// What a proxy trap's answer is checked with when its call returns.
struct TrapCheck {
    trap: String,
    args: Vec<Value>,
    /// The TypeError message strict code throws when the trap answers falsy.
    strict_failure: Option<String>,
}

/// The value a proxy trap's answer stands for, or the error its answer is.
#[inline(never)]
fn settle_trap(heap: &mut Heap, check: TrapCheck, answer: Value) -> Result<Value, Value> {
    match builtins::proxy_invariants::check(&check.trap, &check.args, answer, heap) {
        builtins::native_call::NativeStep::Done(value) => match check.strict_failure {
            Some(message) if !super::ops::is_truthy(&value) => Err(create_native_error(heap, "TypeError", message)),
            _ => Ok(value),
        },
        builtins::native_call::NativeStep::Throw(thrown) => Err(thrown),
        _ => Ok(Value::Undefined),
    }
}

/// What a property operation on a proxy does.
enum ProxyRoute {
    /// Call the handler's trap with `target` first.
    Trap { callee: Value, this_arg: Value, target: Value },
    /// No trap: act on the target.
    Forward(Value),
    /// The proxy was revoked.
    Revoked,
    /// The handler's trap is neither undefined, null nor callable.
    BadTrap,
}

/// How a proxy operation finished in the interpreter loop.
enum ProxyOutcome {
    /// The object is not a proxy: the ordinary path runs.
    NotProxy,
    /// A value was pushed (or a call frame was set up to push it).
    Handled,
    /// The operation ended the run.
    Finished(Completion),
}

fn proxy_route(heap: &mut Heap, proxy_id: usize, trap: &str) -> ProxyRoute {
    let target = heap.proxy_target_value(proxy_id).unwrap_or(Value::Undefined);
    match heap.proxy_handler_value(proxy_id) {
        Some(Value::Null) => ProxyRoute::Revoked,
        Some(handler @ Value::Object(handler_id)) if heap.is_proxy_object(handler_id) => {
            let callee = builtins::proxy::through_handler(heap, handler_id, trap);
            ProxyRoute::Trap { callee, this_arg: handler, target }
        }
        Some(handler @ Value::Object(handler_id)) => {
            let callee = heap.get_prop(handler_id, trap);
            if builtins::is_callable_value(&callee, heap) {
                ProxyRoute::Trap { callee, this_arg: handler, target }
            } else if matches!(callee, Value::Undefined | Value::Null) {
                if trap == "set" {
                    let set = builtins::resolve("Reflect", "set").expect("Reflect.set builtin");
                    return ProxyRoute::Trap { callee: Value::Builtin(set), this_arg: Value::Undefined, target };
                }
                ProxyRoute::Forward(target)
            } else {
                ProxyRoute::BadTrap
            }
        }
        _ => ProxyRoute::Forward(target),
    }
}

/// Runs a proxy's trap (or forwards to its target) for one property operation.
/// `args` follow the target in the trap's arguments; `discard` drops the trap's result.
#[allow(clippy::too_many_arguments)]
fn proxy_operation(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    trace_pc: usize,
    object: &Value,
    trap: &str,
    args: Vec<Value>,
    discard: bool,
    forward: impl FnOnce(&mut Heap, &Value) -> Option<Value>,
) -> Result<ProxyOutcome, VmError> {
    proxy_operation_checked(program, heap, state, chunk, trace_pc, object, trap, args, discard, None, forward)
}

/// As `proxy_operation`; `strict_failure` is the message of the TypeError for a trap that returns
/// a falsy value, when the operation is in strict code.
#[allow(clippy::too_many_arguments)]
fn proxy_operation_checked(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    trace_pc: usize,
    object: &Value,
    trap: &str,
    args: Vec<Value>,
    discard: bool,
    strict_failure: Option<String>,
    forward: impl FnOnce(&mut Heap, &Value) -> Option<Value>,
) -> Result<ProxyOutcome, VmError> {
    let Value::Object(proxy_id) = object else {
        return Ok(ProxyOutcome::NotProxy);
    };
    if !heap.is_proxy_object(*proxy_id) {
        return Ok(ProxyOutcome::NotProxy);
    }
    match proxy_route(heap, *proxy_id, trap) {
        route @ (ProxyRoute::Revoked | ProxyRoute::BadTrap) => {
            let message = if matches!(route, ProxyRoute::BadTrap) { format!("proxy handler's {trap} trap is not a function") } else { format!("Cannot perform '{trap}' on a proxy that has been revoked") };
            let thrown = create_native_error(heap, "TypeError", message);
            Ok(match propagate_call_throw(program, heap, state, chunk, trace_pc, thrown)? {
                Some(completion) => ProxyOutcome::Finished(completion),
                None => ProxyOutcome::Handled,
            })
        }
        ProxyRoute::Trap { mut callee, this_arg, target } => {
            let mut strict_failure = strict_failure;
            if trap == "set" && strict_failure.is_some() && matches!(callee, Value::Builtin(id) if Some(id) == builtins::resolve("Reflect", "set")) {
                callee = Value::Builtin(builtins::resolve("Proxy", "strictSet").expect("Proxy.strictSet builtin"));
                strict_failure = None;
            }
            let mut trap_args = vec![target];
            trap_args.extend(args);
            let (frames, depth) = (state.frames.len(), state.stack.len());
            let invoked = invoke_accessor(program, heap, state, chunk, trace_pc, callee, this_arg, trap_args.clone(), discard);
            let check = TrapCheck { trap: trap.to_string(), args: trap_args, strict_failure };
            if state.frames.len() > frames
                && let Some(frame) = state.frames.last()
            {
                state.strict_traps.insert(frame.id, check);
            } else if !discard
                && invoked.as_ref().is_ok_and(Option::is_none)
                && state.stack.len() > depth
                && let Some(answer) = state.stack.pop()
            {
                match settle_trap(heap, check, answer) {
                    Ok(settled) => state.stack.push(settled),
                    Err(thrown) => {
                        return Ok(match propagate_call_throw(program, heap, state, chunk, trace_pc, thrown)? {
                            Some(completion) => ProxyOutcome::Finished(completion),
                            None => ProxyOutcome::Handled,
                        });
                    }
                }
                return Ok(ProxyOutcome::Handled);
            }
            match invoked? {
                Some(completion) => Ok(ProxyOutcome::Finished(completion)),
                None => Ok(ProxyOutcome::Handled),
            }
        }
        ProxyRoute::Forward(target) => {
            let result = forward(heap, &target);
            if let (Some(Value::Bool(false)), Some(message)) = (&result, strict_failure) {
                let thrown = create_native_error(heap, "TypeError", message);
                return Ok(match propagate_call_throw(program, heap, state, chunk, trace_pc, thrown)? {
                    Some(completion) => ProxyOutcome::Finished(completion),
                    None => ProxyOutcome::Handled,
                });
            }
            if let Some(value) = result {
                state.stack.push(value);
            }
            Ok(ProxyOutcome::Handled)
        }
    }
}

/// The innermost proxy that `object` passes the operation to when the outer
/// ones have no `trap`, and the plain object behind it if it has none either.
fn forwarded_proxy(heap: &mut Heap, object: &Value, trap: &str) -> (Value, Option<usize>) {
    let mut proxy = object.clone();
    while let Value::Object(id) = proxy
        && heap.is_proxy_object(id)
        && let ProxyRoute::Forward(Value::Object(target)) = proxy_route(heap, id, trap)
    {
        if !heap.is_proxy_object(target) {
            return (proxy, Some(target));
        }
        proxy = Value::Object(target);
    }
    (proxy, None)
}

/// `proxy[key]` read: the `get` trap, else the target's property.
fn proxy_get(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    trace_pc: usize,
    object: &Value,
    key: &str,
) -> Result<ProxyOutcome, VmError> {
    let mut asked = match object {
        Value::Object(id) => *id,
        other => match heap.primitive_inherited_proxy(other, key) {
            Some(proxy) => proxy,
            None => return Ok(ProxyOutcome::NotProxy),
        },
    };
    if let Value::Object(id) = object
        && !heap.is_proxy_object(*id)
    {
        if heap.is_host_named(*id, key) {
            let value = crate::host::named_via_host(*id, key, heap).unwrap_or(Value::Undefined);
            state.stack.push(value);
            return Ok(ProxyOutcome::Handled);
        }
        match heap.inherited_proxy(*id, key) {
            Some(proxy) => asked = proxy,
            None => return Ok(ProxyOutcome::NotProxy),
        }
    }
    let (proxy, target) = forwarded_proxy(heap, &Value::Object(asked), "get");
    if let Some(target) = target
        && let Some(getter) = heap.host_getter(target, key).or_else(|| heap.accessor_getter(target, key))
    {
        if matches!(getter, Value::Undefined) {
            state.stack.push(Value::Undefined);
            return Ok(ProxyOutcome::Handled);
        }
        return Ok(match invoke_accessor(program, heap, state, chunk, trace_pc, getter, object.clone(), Vec::new(), false)? {
            Some(completion) => ProxyOutcome::Finished(completion),
            None => ProxyOutcome::Handled,
        });
    }
    let key_value = heap.property_key_value(key);
    proxy_operation(
        program,
        heap,
        state,
        chunk,
        trace_pc,
        &proxy,
        "get",
        vec![key_value, object.clone()],
        false,
        |heap, target| Some(resolve_get_prop(target, key, None, heap)),
    )
}

/// `proxy[key] = value` write: the `set` trap, else the target's property.
fn proxy_set(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    trace_pc: usize,
    object: &Value,
    key: &str,
    value: &Value,
) -> Result<ProxyOutcome, VmError> {
    let asked = match object {
        Value::Object(id) if heap.is_proxy_object(*id) => object.clone(),
        Value::Object(id) => match heap.inherited_proxy(*id, key) {
            Some(proxy) if !matches!(proxy_route(heap, proxy, "set"), ProxyRoute::Forward(_)) => Value::Object(proxy),
            _ => return Ok(ProxyOutcome::NotProxy),
        },
        primitive if primitive.is_primitive() => match heap.primitive_inherited_proxy(primitive, key) {
            Some(proxy) if !matches!(proxy_route(heap, proxy, "set"), ProxyRoute::Forward(_)) => Value::Object(proxy),
            _ => return Ok(ProxyOutcome::NotProxy),
        },
        _ => return Ok(ProxyOutcome::NotProxy),
    };
    let key_value = heap.property_key_value(key);
    let written = value.clone();
    // An assignment is an expression: its value stays on the stack, as for accessors.
    state.stack.push(written.clone());
    let (proxy, target) = forwarded_proxy(heap, &asked, "set");
    if let Some(target) = target
        && let Some(setter) = heap.host_setter(target, key).or_else(|| heap.js_accessor(target, key).map(|(_, setter)| setter))
        && !matches!(setter, Value::Undefined)
    {
        return Ok(match invoke_accessor(program, heap, state, chunk, trace_pc, setter, object.clone(), vec![written], true)? {
            Some(completion) => ProxyOutcome::Finished(completion),
            None => ProxyOutcome::Handled,
        });
    }
    let strict_failure = chunk.is_strict.then(|| format!("'set' on proxy: trap returned falsish for property '{key}'"));
    proxy_operation_checked(
        program,
        heap,
        state,
        chunk,
        trace_pc,
        &proxy,
        "set",
        vec![key_value, written.clone(), object.clone()],
        true,
        strict_failure,
        |heap, target| {
            crate::runtime::builtins::proxy::ordinary_set(target, key, written, heap);
            None
        },
    )
}

/// `key in proxy`: the `has` trap, else whether the target has the key.
fn proxy_has(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    trace_pc: usize,
    object: &Value,
    key: &str,
) -> Result<ProxyOutcome, VmError> {
    let Value::Object(id) = object else {
        return Ok(ProxyOutcome::NotProxy);
    };
    let mut asked = *id;
    if !heap.is_proxy_object(*id) {
        if heap.is_host_named(*id, key) {
            let known = crate::host::named_via_host(*id, key, heap).is_some();
            state.stack.push(Value::Bool(known));
            return Ok(ProxyOutcome::Handled);
        }
        match heap.inherited_proxy(*id, key) {
            Some(proxy) => asked = proxy,
            None => return Ok(ProxyOutcome::NotProxy),
        }
    }
    let (proxy, _) = forwarded_proxy(heap, &Value::Object(asked), "has");
    let key_value = heap.property_key_value(key);
    proxy_operation(
        program,
        heap,
        state,
        chunk,
        trace_pc,
        &proxy,
        "has",
        vec![key_value],
        false,
        |heap, target| {
            Some(Value::Bool(crate::runtime::builtins::proxy::ordinary_has(target, key, heap)))
        },
    )
}

/// `delete proxy[key]`: the `deleteProperty` trap, else deletes from the target.
fn proxy_delete(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    trace_pc: usize,
    object: &Value,
    key: &str,
) -> Result<ProxyOutcome, VmError> {
    if !matches!(object, Value::Object(id) if heap.is_proxy_object(*id)) {
        return Ok(ProxyOutcome::NotProxy);
    }
    let (proxy, _) = forwarded_proxy(heap, object, "deleteProperty");
    let key_value = heap.property_key_value(key);
    let strict_failure = chunk.is_strict.then(|| format!("'deleteProperty' on proxy: trap returned falsish for property '{key}'"));
    proxy_operation_checked(
        program,
        heap,
        state,
        chunk,
        trace_pc,
        &proxy,
        "deleteProperty",
        vec![key_value],
        false,
        strict_failure,
        |heap, target| Some(Value::Bool(crate::runtime::builtins::proxy::ordinary_delete(target, key, heap))),
    )
}

/// `new proxy(...args)`: the `construct` trap, else `Reflect.construct` on the target.
fn proxy_construct(
    program: &Program,
    heap: &mut Heap,
    state: &mut RunState,
    chunk: &BytecodeChunk,
    trace_pc: usize,
    proxy_id: usize,
    args: &[Value],
) -> Result<ProxyOutcome, VmError> {
    let array = heap.alloc_array();
    for value in args {
        heap.array_push(array, value.clone());
    }
    let reflect_construct = builtins::resolve("Reflect", "construct").expect("Reflect.construct builtin");
    Ok(match invoke_accessor(
        program,
        heap,
        state,
        chunk,
        trace_pc,
        Value::Builtin(reflect_construct),
        Value::Undefined,
        vec![Value::Object(proxy_id), Value::Array(array)],
        false,
    )? {
        Some(completion) => ProxyOutcome::Finished(completion),
        None => ProxyOutcome::Handled,
    })
}

/// A BigInt operation that the spec makes a RangeError: division or remainder
/// by zero, or a negative BigInt exponent. Returns the RangeError message.
fn bigint_range_error(op: u8, lhs: &Value, rhs: &Value) -> Option<&'static str> {
    let (Value::BigInt(_), Value::BigInt(b)) = (lhs, rhs) else {
        return None;
    };
    let b = crate::runtime::bigint::BigInt::parse_radix(b, 10)?;
    match op {
        0x13 | 0x15 if b.is_zero() => Some("Division by zero"),
        0x16 if b.is_negative() => Some("Exponent must be non-negative"),
        _ => None,
    }
}

/// Where a script was when a host stopped it: the innermost function's
/// position in its source, and how many calls deep it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPoint {
    /// 1-based line and column in the function's script.
    pub line: u32,
    pub column: u32,
    /// Number of active script frames when the run was stopped.
    pub depth: usize,
    /// The first line of the innermost function's source, e.g. `function f(a) {`.
    pub function_head: String,
    /// About 80 characters of source at the position.
    pub snippet: String,
}

/// Where a run is, for a host that stopped it. Always recorded: a chunk
/// without positions or source text (engine-provided code) gives zeros or
/// empty text, but the depth is still known.
fn execution_point(chunk: &BytecodeChunk, pc: usize, depth: usize) -> ExecutionPoint {
    let (line, column) = chunk.position_at(pc).unwrap_or((0, 0));
    let source = chunk.source_span.as_ref();
    let function_head = source
        .and_then(|source| source.function_text())
        .and_then(|body| body.lines().next())
        .unwrap_or_default()
        .trim()
        .to_string();
    let snippet = source
        .and_then(|source| source.text.as_deref())
        .and_then(|text| text.lines().nth((line as usize).saturating_sub(1)))
        .map(|text| crate::diagnostics::span::text_from_column(text, column, 80))
        .unwrap_or_default();
    ExecutionPoint { line, column, depth, function_head, snippet }
}

/// Records the frames an error builtin about to run will put in its `stack`.
fn note_error_frames(
    heap: &mut Heap,
    builtin_id: u32,
    program: &Program,
    state: &RunState<'_>,
    chunk: &BytecodeChunk,
    pc: usize,
) {
    if builtins::is_error_builtin(builtin_id) {
        let frames = stack_trace_lines(heap, program, state, chunk, pc);
        heap.pending_error_frames = Some(frames);
    }
}

/// With `LIORA_HEAP_STATS` set, prints the heap's counts and the frame and
/// stack depths about every two seconds of execution (checked every 2^20 ops).
fn heap_stats_tick(program: &Program, heap: &Heap, state: &RunState<'_>) {
    thread_local! {
        static TICKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static LAST: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("LIORA_HEAP_STATS").is_some()) {
        return;
    }
    let ticks = TICKS.with(|t| {
        let n = t.get().wrapping_add(1);
        t.set(n);
        n
    });
    if ticks & ((1 << 20) - 1) != 0 {
        return;
    }
    let now = std::time::Instant::now();
    let due = LAST.with(|l| match l.get() {
        Some(last) if now.duration_since(last).as_secs_f64() < 2.0 => false,
        _ => {
            l.set(Some(now));
            true
        }
    });
    if due {
        let top: Vec<String> = state
            .frames
            .iter()
            .rev()
            .take(16)
            .map(|f| match program.chunks.get(f.chunk_index) {
                Some(chunk) => {
                    let name = chunk_function_name(chunk).unwrap_or_else(|| "?".to_string());
                    let start = chunk.source_span.as_ref().map(|s| s.start).unwrap_or(u32::MAX);
                    let op = chunk.code.get(f.pc).copied().map(crate::ir::disasm::opcode_name).unwrap_or("?");
                    let text: String = chunk
                        .source_span
                        .as_ref()
                        .and_then(|s| s.function_text())
                        .unwrap_or("")
                        .chars()
                        .take(60)
                        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                        .collect();
                    format!("{name}@{start}:{}:{op} <{text}>", f.pc)
                }
                None => format!("#{}", f.chunk_index),
            })
            .collect();
        eprintln!(
            "[heap] frames={} stack={} top={:?} {}",
            state.frames.len(),
            state.stack.len(),
            top,
            heap.stats_line()
        );
    }
}


/// The function a profile sample belongs to: `script:name@start`.
fn profile_describe(heap: &Heap, chunk: &BytecodeChunk, pc: usize) -> String {
    let _ = pc;
    let name = chunk_function_name(chunk).unwrap_or_else(|| "<anonymous>".to_string());
    let start = chunk.source_span.as_ref().map(|s| s.start).unwrap_or(u32::MAX);
    let script = chunk
        .source_span
        .as_ref()
        .and_then(|s| s.text.as_ref())
        .and_then(|t| heap.script_names_by_text.get(&(std::rc::Rc::as_ptr(t) as *const u8 as usize)))
        .map(|(name, _)| name.clone())
        .unwrap_or_else(|| "<anonymous>".to_string());
    format!("{script}:{name}@{start}")
}
