//! Array methods that call a function per element (`forEach`, `map`,
//! `filter`, `find`, `reduce`, `sort` with a comparator, ...). They work on
//! arrays and array-likes, and call back into script through
//! [`native_call`](super::native_call).
//!
//! An array-like's `length` can be huge while it holds a few elements, so
//! the methods visit the indices that are present, as the spec's
//! `HasProperty` checks do, and never reserve memory by `length`.
use crate::runtime::JsStr;

use std::rc::Rc;

use super::native_call::{self, AbruptFn, Each, NativeStep};
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, to_length, to_number};
use crate::ir::bytecode::ConstEntry;
use crate::runtime::{Heap, Value};
use crate::vm::Program;

fn receiver_length(heap: &Heap, receiver: &Value) -> usize {
    match receiver {
        Value::Array(id) => heap.array_len(*id),
        Value::String(text) => text.units(),
        Value::Object(id) => {
            let length = to_number(&heap.get_prop(*id, "length"));
            if length.is_finite() && length > 0.0 { length.min(9_007_199_254_740_991.0) as usize } else { 0 }
        }
        _ => 0,
    }
}

fn element(heap: &Heap, receiver: &Value, index: usize) -> Value {
    match receiver {
        Value::Array(id) => heap
            .array_elements(*id)
            .and_then(|elements| elements.get(index).cloned())
            .unwrap_or(Value::Undefined),
        Value::String(text) => text.char_at(index).map_or(Value::Undefined, Value::String),
        Value::Object(id) => heap.get_prop(*id, &index.to_string()),
        _ => Value::Undefined,
    }
}

/// The indices a callback method visits, ascending.
#[derive(Clone)]
enum Visited {
    /// Every index below this.
    All(usize),
    Some(Rc<[usize]>),
}

impl Visited {
    fn len(&self) -> usize {
        match self {
            Self::All(count) => *count,
            Self::Some(indices) => indices.len(),
        }
    }

    /// The `n`th index visited.
    fn at(&self, n: usize) -> usize {
        match self {
            Self::All(_) => n,
            Self::Some(indices) => indices[n],
        }
    }

    fn iter(&self) -> impl Iterator<Item = usize> {
        (0..self.len()).map(|n| self.at(n))
    }
}

/// Every index of an array or string, and the present ones of an array-like.
fn visited(heap: &Heap, receiver: &Value, length: usize) -> Visited {
    match receiver {
        Value::Object(id) => Visited::Some(heap.index_keys_below(*id, length).into()),
        // A hole is not an element: the callback methods skip it.
        Value::Array(id) if heap.array_has_holes(*id) => Visited::Some((0..length).filter(|&index| !heap.array_is_hole(*id, index)).collect()),
        _ => Visited::All(length),
    }
}

/// Whether an earlier callback removed the element: it is skipped then.
fn gone(heap: &Heap, receiver: &Value, index: usize) -> bool {
    matches!(receiver, Value::Array(id) if index >= heap.array_len(*id) || heap.array_is_hole(*id, index))
}

/// Room to reserve for results: never more than is cheap.
fn reserve(count: usize) -> usize {
    count.min(1024)
}

fn index_value(index: usize) -> Value {
    i32::try_from(index).map(Value::Int).unwrap_or(Value::Number(index as f64))
}

/// The receiver, callback and `thisArg` of a callback method.
fn parts(args: &[Value], heap: &mut Heap, method: &str) -> Result<(Value, Value, Value), BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(receiver, Value::Undefined | Value::Null) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from(format!("Array.prototype.{method} called on null or undefined")))],
            heap,
        )));
    }
    let receiver = match receiver {
        Value::String(_) | Value::Number(_) | Value::Int(_) | Value::Bool(_) | Value::Symbol(_) | Value::BigInt(_) => Value::Object(heap.wrap_primitive(receiver)),
        object => object,
    };
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    Ok((receiver, callback, args.get(2).cloned().unwrap_or(Value::Undefined)))
}

/// What an `Each` over `receiver` holds: the receiver the closures captured, and what `state` adds.
fn holding<S: 'static>(receiver: &Value, state: impl Fn(&S, &mut Vec<Value>) + 'static) -> Option<Rc<dyn Fn(&S, &mut Vec<Value>)>> {
    let receiver = receiver.clone();
    Some(Rc::new(move |s, held| {
        held.push(receiver.clone());
        state(s, held);
    }))
}

/// `(element, index, receiver)` for the `n`th visited index, read when called.
fn element_args<S>(receiver: Value, indices: Visited) -> Rc<dyn Fn(&mut Heap, &S, usize) -> Vec<Value>> {
    Rc::new(move |heap, _, n| {
        let index = indices.at(n);
        if gone(heap, &receiver, index) {
            return Vec::new();
        }
        vec![element(heap, &receiver, index), index_value(index), receiver.clone()]
    })
}

fn new_array(heap: &mut Heap, values: Vec<Value>) -> Value {
    let id = heap.alloc_array();
    heap.array_splice(id, values);
    Value::Array(id)
}

/// The callback's `length` as the spec reads it: a `length` that is an object
/// converts through script (`valueOf`/`toString`), and the callback check
/// comes after it, so the continuation runs there.
fn with_length(receiver: Value, heap: &mut Heap, then: Box<dyn FnOnce(usize, &mut Heap) -> NativeStep>) -> NativeStep {
    if !matches!(receiver, Value::Object(_)) {
        let length = receiver_length(heap, &receiver);
        return then(length, heap);
    }
    let abrupt: AbruptFn = Rc::new(|_: &mut Heap, thrown: Value| NativeStep::Throw(thrown));
    native_call::get_step(
        receiver,
        "length",
        heap,
        Box::new(move |raw, heap| {
            native_call::to_primitive(
                raw,
                native_call::Hint::Number,
                heap,
                Box::new(move |primitive, heap| {
                    if matches!(primitive, Value::Symbol(_)) {
                        return NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("Cannot convert a Symbol value to a number".to_string()))], heap));
                    }
                    then(to_length(&primitive), heap)
                }),
            )
        }),
        abrupt,
    )
}

/// The callback check after the length conversion, as a step.
fn callable_step(callback: &Value, heap: &mut Heap, method: &str) -> Result<(), NativeStep> {
    if is_callable_value(callback, heap) {
        Ok(())
    } else {
        Err(NativeStep::Throw(error::type_error(
            &[Value::String(JsStr::from(format!("Array.prototype.{method}: callback is not a function")))],
            heap,
        )))
    }
}

pub fn for_each(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (receiver, callee, this_arg) = parts(args, ctx.heap, "forEach")?;
    let step = with_length(receiver.clone(), ctx.heap, Box::new(move |length, heap| {
        if let Err(step) = callable_step(&callee, heap, "forEach") {
            return step;
        }
        let indices = visited(heap, &receiver, length);
        let each = Each {
            callee,
            this_arg,
            count: indices.len(),
            held: holding(&receiver, |_: &(), _| {}),
            args: element_args(receiver, indices),
            step: Rc::new(|_, _: &mut (), _, _| true),
            finish: Rc::new(|_, _| Value::Undefined),
        };
        each.start((), heap)
    }));
    native_call::run(step, ctx.heap)
}

pub fn map(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (receiver, callee, this_arg) = parts(args, ctx.heap, "map")?;
    let step = with_length(receiver.clone(), ctx.heap, Box::new(move |length, heap| {
        if let Err(step) = callable_step(&callee, heap, "map") {
            return step;
        }
        let indices = visited(heap, &receiver, length);
        let positions = indices.clone();
        // The result keeps the receiver's subclass (approximating its species).
        let source = receiver.clone();
        let each = Each {
            callee,
            this_arg,
            count: indices.len(),
            held: holding(&receiver, |out: &Vec<(usize, Value)>, held| held.extend(out.iter().map(|(_, value)| value.clone()))),
            args: element_args(receiver, indices),
            step: Rc::new(move |_, out: &mut Vec<(usize, Value)>, n, value| {
                out.push((positions.at(n), value));
                true
            }),
            finish: Rc::new(move |heap, out| {
                let result = if out.len() == length {
                    new_array(heap, out.into_iter().map(|(_, value)| value).collect())
                } else {
                    // Holes stay holes: only the visited indices are set.
                    let id = heap.alloc_array();
                    for (index, value) in out {
                        heap.set_array_prop(id, &index.to_string(), value);
                    }
                    heap.set_array_prop(id, "length", index_value(length));
                    Value::Array(id)
                };
                heap.inherit_exotic_prototype(&source, &result);
                result
            }),
        };
        each.start(Vec::with_capacity(reserve(length)), heap)
    }));
    native_call::run(step, ctx.heap)
}

pub fn filter(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (receiver, callee, this_arg) = parts(args, ctx.heap, "filter")?;
    let step = with_length(receiver.clone(), ctx.heap, Box::new(move |length, heap| {
        if let Err(step) = callable_step(&callee, heap, "filter") {
            return step;
        }
        let source = receiver.clone();
        let receiver_for_held = receiver.clone();
        let indices = visited(heap, &receiver, length);
        let build = element_args(receiver, indices.clone());
        // The value the callback saw is the one kept.
        let seen = Rc::new(std::cell::RefCell::new(Value::Undefined));
        let kept = seen.clone();
        let held_seen = seen.clone();
        let each = Each {
            callee,
            this_arg,
            count: indices.len(),
            held: holding(&receiver_for_held, move |out: &Vec<Value>, held| {
                held.extend(out.iter().cloned());
                held.push(held_seen.borrow().clone());
            }),
            args: Rc::new(move |heap, out: &Vec<Value>, n| {
                let args = build(heap, out, n);
                if let Some(value) = args.first() {
                    *seen.borrow_mut() = value.clone();
                }
                args
            }),
            step: Rc::new(move |_, out: &mut Vec<Value>, _, value| {
                if is_truthy(&value) {
                    out.push(kept.replace(Value::Undefined));
                }
                true
            }),
            finish: Rc::new(move |heap, out| {
                let result = new_array(heap, out);
                heap.inherit_exotic_prototype(&source, &result);
                result
            }),
        };
        each.start(Vec::new(), heap)
    }));
    native_call::run(step, ctx.heap)
}

/// `some` and `every`: stop at the first result equal to `stop_on`.
fn short_circuit(args: &[Value], ctx: &mut BuiltinContext, method: &'static str, stop_on: bool) -> Result<Value, BuiltinError> {
    let (receiver, callee, this_arg) = parts(args, ctx.heap, method)?;
    let step = with_length(receiver.clone(), ctx.heap, Box::new(move |length, heap| {
        if let Err(step) = callable_step(&callee, heap, method) {
            return step;
        }
        let indices = visited(heap, &receiver, length);
        let each = Each {
            callee,
            this_arg,
            count: indices.len(),
            held: holding(&receiver, |_: &bool, _| {}),
            args: element_args(receiver, indices),
            step: Rc::new(move |_, stopped: &mut bool, _, value| {
                *stopped = is_truthy(&value) == stop_on;
                !*stopped
            }),
            finish: Rc::new(move |_, stopped| Value::Bool(if stopped { stop_on } else { !stop_on })),
        };
        each.start(false, heap)
    }));
    native_call::run(step, ctx.heap)
}

pub fn some(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    short_circuit(args, ctx, "some", true)
}

pub fn every(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    short_circuit(args, ctx, "every", false)
}

/// `find`, `findIndex`, `findLast` and `findLastIndex`.
fn find_with(args: &[Value], ctx: &mut BuiltinContext, method: &'static str, last: bool, want_index: bool) -> Result<Value, BuiltinError> {
    let (receiver, callee, this_arg) = parts(args, ctx.heap, method)?;
    let step = with_length(receiver.clone(), ctx.heap, Box::new(move |length, heap| {
        if let Err(step) = callable_step(&callee, heap, method) {
            return step;
        }
        let order = visited(heap, &receiver, length);
        let count = order.len();
        let at = move |n: usize| if last { order.at(count - 1 - n) } else { order.at(n) };
        let pick = at.clone();
        let source = receiver.clone();
        let each = Each {
            callee,
            this_arg,
            count,
            held: holding(&source, |_: &Option<usize>, _| {}),
            args: Rc::new(move |heap, _: &Option<usize>, n| {
                let index = at(n);
                vec![element(heap, &receiver, index), index_value(index), receiver.clone()]
            }),
            step: Rc::new(move |_, found: &mut Option<usize>, n, value| {
                if is_truthy(&value) {
                    *found = Some(pick(n));
                }
                found.is_none()
            }),
            finish: Rc::new(move |heap, found| match (found, want_index) {
                (Some(index), true) => index_value(index),
                (None, true) => Value::Int(-1),
                (Some(index), false) => element(heap, &source, index),
                (None, false) => Value::Undefined,
            }),
        };
        each.start(None, heap)
    }));
    native_call::run(step, ctx.heap)
}

pub fn find(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    find_with(args, ctx, "find", false, false)
}

pub fn find_index(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    find_with(args, ctx, "findIndex", false, true)
}

pub fn find_last(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    find_with(args, ctx, "findLast", true, false)
}

pub fn find_last_index(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    find_with(args, ctx, "findLastIndex", true, true)
}

fn reduce_with(args: &[Value], ctx: &mut BuiltinContext, method: &'static str, right: bool) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(receiver, Value::Undefined | Value::Null) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from(format!("Array.prototype.{method} called on null or undefined")))],
            ctx.heap,
        )));
    }
    let callee = args.get(1).cloned().unwrap_or(Value::Undefined);
    let explicit = (args.len() > 2).then(|| args[2].clone());
    let step = with_length(receiver.clone(), ctx.heap, Box::new(move |length, heap| {
        if let Err(step) = callable_step(&callee, heap, method) {
            return step;
        }
        let order = visited(heap, &receiver, length);
        let count = order.len();
        let at = move |n: usize| if right { order.at(count - 1 - n) } else { order.at(n) };
        let (initial, skip) = match explicit {
            Some(initial) => (initial, 0),
            None if count == 0 => {
                return NativeStep::Throw(error::type_error(
                    &[Value::String(JsStr::from("Reduce of empty array with no initial value".to_string()))],
                    heap,
                ));
            }
            None => (element(heap, &receiver, at(0)), 1),
        };
        let each = Each {
            callee,
            this_arg: Value::Undefined,
            count: count - skip,
            held: holding(&receiver, |accumulator: &Value, held| held.push(accumulator.clone())),
            args: Rc::new(move |heap, accumulator: &Value, n| {
                let index = at(n + skip);
                if gone(heap, &receiver, index) {
                    return Vec::new();
                }
                vec![accumulator.clone(), element(heap, &receiver, index), index_value(index), receiver.clone()]
            }),
            step: Rc::new(|_, accumulator: &mut Value, _, value| {
                *accumulator = value;
                true
            }),
            finish: Rc::new(|_, accumulator| accumulator),
        };
        each.start(initial, heap)
    }));
    native_call::run(step, ctx.heap)
}

pub fn reduce(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    reduce_with(args, ctx, "reduce", false)
}

pub fn reduce_right(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    reduce_with(args, ctx, "reduceRight", true)
}

pub fn flat_map(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (receiver, callee, this_arg) = parts(args, ctx.heap, "flatMap")?;
    let step = with_length(receiver.clone(), ctx.heap, Box::new(move |length, heap| {
        if let Err(step) = callable_step(&callee, heap, "flatMap") {
            return step;
        }
        let indices = visited(heap, &receiver, length);
        let each = Each {
            callee,
            this_arg,
            count: indices.len(),
            held: holding(&receiver, |out: &Vec<Value>, held| held.extend(out.iter().cloned())),
            args: element_args(receiver, indices),
            step: Rc::new(|heap, out: &mut Vec<Value>, _, value| {
                match value {
                    Value::Array(id) => out.extend(heap.array_elements(id).map(|e| e.to_vec()).unwrap_or_default()),
                    other => out.push(other),
                }
                true
            }),
            finish: Rc::new(|heap, out| new_array(heap, out)),
        };
        each.start(Vec::new(), heap)
    }));
    native_call::run(step, ctx.heap)
}

/// A bottom-up merge sort that stops for each comparison, so the comparator
/// can be script. Stable, as the spec requires.
struct MergeSort {
    items: Vec<Value>,
    scratch: Vec<Value>,
    width: usize,
    mid: usize,
    hi: usize,
    i: usize,
    j: usize,
    k: usize,
}

impl MergeSort {
    fn new(items: Vec<Value>) -> Self {
        let mut sort = Self { scratch: items.clone(), items, width: 1, mid: 0, hi: 0, i: 0, j: 0, k: 0 };
        sort.begin_run(0);
        sort
    }

    fn begin_run(&mut self, lo: usize) {
        let n = self.items.len();
        self.mid = (lo + self.width).min(n);
        self.hi = (lo + 2 * self.width).min(n);
        self.i = lo;
        self.j = self.mid;
        self.k = lo;
    }

    /// Advances until two values need comparing; `None` once sorted.
    fn next_pair(&mut self) -> Option<(Value, Value)> {
        let n = self.items.len();
        loop {
            if self.width >= n {
                return None;
            }
            if self.i < self.mid && self.j < self.hi {
                return Some((self.items[self.i].clone(), self.items[self.j].clone()));
            }
            while self.i < self.mid {
                self.scratch[self.k] = self.items[self.i].clone();
                self.i += 1;
                self.k += 1;
            }
            while self.j < self.hi {
                self.scratch[self.k] = self.items[self.j].clone();
                self.j += 1;
                self.k += 1;
            }
            if self.hi < n {
                self.begin_run(self.hi);
            } else {
                std::mem::swap(&mut self.items, &mut self.scratch);
                self.width *= 2;
                self.begin_run(0);
            }
        }
    }

    /// Takes the left value unless the comparator put it after the right.
    fn decide(&mut self, order: f64) {
        if order > 0.0 {
            self.scratch[self.k] = self.items[self.j].clone();
            self.j += 1;
        } else {
            self.scratch[self.k] = self.items[self.i].clone();
            self.i += 1;
        }
        self.k += 1;
    }
}

/// What a finished sort does with the sorted values.
enum Finish {
    /// Writes them back into the array or array-like that was sorted.
    InPlace { target: Value, present: Visited },
    /// Makes a new array of them.
    Copy,
}

impl Finish {
    fn run(self, heap: &mut Heap, sorted: Vec<Value>) -> Value {
        match self {
            Finish::Copy => new_array(heap, sorted),
            Finish::InPlace { target, present } => {
                match &target {
                    Value::Array(id) => heap.array_splice(*id, sorted),
                    Value::Object(id) => {
                        // Sorted values fill the lowest indices; the rest are deleted.
                        let filled = sorted.len();
                        for (index, value) in sorted.into_iter().enumerate() {
                            heap.set_prop(*id, &index.to_string(), value);
                        }
                        for index in present.iter().filter(|index| *index >= filled) {
                            heap.delete_prop(*id, &index.to_string());
                        }
                    }
                    _ => {}
                }
                target
            }
        }
    }

    fn held(&self, out: &mut Vec<Value>) {
        if let Finish::InPlace { target, .. } = self {
            out.push(target.clone());
        }
    }
}

struct Comparing {
    sort: MergeSort,
    comparator: Value,
    undefined: usize,
    finish: Finish,
}

impl Comparing {
    fn step(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        match self.sort.next_pair() {
            None => {
                let Comparing { sort, undefined, finish, .. } = *self;
                let mut sorted = sort.items;
                sorted.extend(std::iter::repeat_n(Value::Undefined, undefined));
                NativeStep::Done(finish.run(heap, sorted))
            }
            Some((a, b)) => NativeStep::Repeat { callee: self.comparator.clone(), this_arg: Value::Undefined, args: vec![a, b], then: self },
        }
    }

    fn decided(mut self: Box<Self>, order: Value, heap: &mut Heap) -> NativeStep {
        if matches!(order, Value::Symbol(_) | Value::BigInt(_)) {
            return NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("Cannot convert the comparison result to a number".to_string()))], heap));
        }
        let order = to_number(&order);
        self.sort.decide(if order.is_nan() { 0.0 } else { order });
        self.step(heap)
    }
}

impl native_call::Turns for Comparing {
    fn turn(self: Box<Self>, order: Value, heap: &mut Heap) -> NativeStep {
        if !native_call::is_object(&order) {
            return self.decided(order, heap);
        }
        native_call::to_primitive(order, native_call::Hint::Number, heap, Box::new(move |order, heap| self.decided(order, heap)))
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.sort.items.iter().chain(&self.sort.scratch).cloned());
        out.push(self.comparator.clone());
        self.finish.held(out);
        true
    }
}

/// What a comparator that only subtracts orders by, `(a, b) => a - b` or `(a, b) => a.key - b.key`:
/// whether from high to low, and the key.
fn subtracts(comparator: &Value, program: Option<&Program>, heap: &mut Heap) -> Option<(bool, Option<JsStr>)> {
    heap.make_ready(comparator);
    let chunk = match *comparator {
        Value::DynamicFunction(function) => heap.dynamic_chunks.get(function).map(|chunk| &**chunk)?,
        Value::Function(function) => program?.chunks.get(function)?,
        _ => return None,
    };
    if chunk.param_slots < 2 || chunk.is_async || chunk.is_generator || chunk.rest_param_index.is_some() {
        return None;
    }
    let name = |at: u8| match chunk.constants.get(at as usize) {
        Some(ConstEntry::String(name)) => Some(name),
        _ => None,
    };
    let (first, second, key) = match *chunk.code.get(..6)? {
        [0x03, a, 0x03, b, 0x11, 0x20] => (a, b, None),
        [0x03, a, 0x52, key, 0x03, b] => match *chunk.code.get(6..10)? {
            [0x52, same, 0x11, 0x20] if matches!((name(key), name(same)), (Some(first), Some(second)) if first == second) => (a, b, Some(key)),
            _ => return None,
        },
        _ => return None,
    };
    let key = key.and_then(name).cloned();
    match (first, second) {
        (0, 1) => Some((false, key)),
        (1, 0) => Some((true, key)),
        _ => None,
    }
}

/// The defined `values` in the order of a comparator that only subtracts numbers.
fn by_number(values: &[Value], comparator: &Value, program: Option<&Program>, heap: &mut Heap) -> Option<Vec<Value>> {
    let (falling, key) = subtracts(comparator, program, heap)?;
    let number = |value: &Value| match value {
        Value::Int(number) => Some(f64::from(*number)),
        Value::Number(number) if !number.is_nan() => Some(*number),
        _ => None,
    };
    let mut keyed = Vec::with_capacity(values.len());
    for value in values.iter().filter(|value| !matches!(value, Value::Undefined)) {
        let by = match &key {
            None => number(value)?,
            Some(key) => number(&heap.read_computed(value, key)?)?,
        };
        keyed.push((by, value.clone()));
    }
    keyed.sort_by(|(a, _), (b, _)| if falling { b.partial_cmp(a) } else { a.partial_cmp(b) }.unwrap_or(std::cmp::Ordering::Equal));
    Some(keyed.into_iter().map(|(_, value)| value).collect())
}

/// Sorts `values` with a script comparator; `undefined`s go last, uncompared.
fn sort_values(values: Vec<Value>, comparator: Value, finish: Finish, program: Option<&Program>, heap: &mut Heap) -> NativeStep {
    if let Some(mut sorted) = by_number(&values, &comparator, program, heap) {
        sorted.resize(values.len(), Value::Undefined);
        return NativeStep::Done(finish.run(heap, sorted));
    }
    let undefined = values.iter().filter(|v| matches!(v, Value::Undefined)).count();
    let defined: Vec<Value> = values.into_iter().filter(|v| !matches!(v, Value::Undefined)).collect();
    Box::new(Comparing { sort: MergeSort::new(defined), comparator, undefined, finish }).step(heap)
}

fn comparator(args: &[Value], heap: &mut Heap, method: &str) -> Result<Option<Value>, BuiltinError> {
    match args.get(1) {
        None | Some(Value::Undefined) => Ok(None),
        Some(callback) if is_callable_value(callback, heap) => Ok(Some(callback.clone())),
        Some(_) => Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from(format!("Array.prototype.{method}: the comparison function must be either a function or undefined")))],
            heap,
        ))),
    }
}

/// The values a sort orders: the present elements, as the spec collects them.
fn snapshot(heap: &Heap, receiver: &Value) -> Vec<Value> {
    visited(heap, receiver, receiver_length(heap, receiver)).iter().map(|index| element(heap, receiver, index)).collect()
}

pub fn sort(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(compare) = comparator(args, ctx.heap, "sort")? else {
        return Ok(super::array::sort(args, ctx.heap));
    };
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let present = visited(ctx.heap, &receiver, receiver_length(ctx.heap, &receiver));
    let values = snapshot(ctx.heap, &receiver);
    let finish = Finish::InPlace { target: receiver, present };
    let step = sort_values(values, compare, finish, ctx.program, ctx.heap);
    native_call::run(step, ctx.heap)
}

pub fn to_sorted(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(compare) = comparator(args, ctx.heap, "toSorted")? else {
        return Ok(super::array::to_sorted(args, ctx.heap));
    };
    let values = snapshot(ctx.heap, &args.first().cloned().unwrap_or(Value::Undefined));
    let step = sort_values(values, compare, Finish::Copy, ctx.program, ctx.heap);
    native_call::run(step, ctx.heap)
}

/// `Array.from(items, mapFn, thisArg)`: iterables through their iterator
/// (Sets, Maps, generators, strings, objects with `Symbol.iterator`),
/// anything else as an array-like.
pub fn from(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let source = args.first().cloned().unwrap_or(Value::Undefined);
    let map_fn = args.get(1).cloned().unwrap_or(Value::Undefined);
    let this_arg = args.get(2).cloned().unwrap_or(Value::Undefined);
    if !matches!(map_fn, Value::Undefined) && !is_callable_value(&map_fn, ctx.heap) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from("Array.from: when provided, the second argument must be a function".to_string()))],
            ctx.heap,
        )));
    }
    let iterable = match &source {
        Value::Set(_) | Value::Map(_) | Value::Generator(_) | Value::String(_) => true,
        Value::Array(id) => !ctx.heap.array_attrs_is_empty() && ctx.heap.array_has_accessors(*id),
        Value::Object(id) => !matches!(ctx.heap.get_prop(*id, "Symbol.iterator"), Value::Undefined | Value::Null),
        _ => false,
    };
    if iterable && !matches!(map_fn, Value::Undefined) {
        let collected = ctx.heap.alloc_array();
        let start = match &source {
            Value::Object(id) => {
                let method = ctx.heap.get_prop(*id, "Symbol.iterator");
                if !is_callable_value(&method, ctx.heap) {
                    return Err(BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from("object is not iterable".to_string()))], ctx.heap)));
                }
                NativeStep::Call {
                    callee: method,
                    this_arg: source.clone(),
                    args: Vec::new(),
                    then: Box::new(move |iterator, heap| from_iterator_mapped(iterator, map_fn, this_arg, collected, 0, heap)),
                }
            }
            _ => match super::iterator::get_iterator(&[source.clone()], ctx) {
                Ok(iterator) => from_iterator_mapped(iterator, map_fn.clone(), this_arg.clone(), collected, 0, ctx.heap),
                Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
                Err(other) => return Err(other),
            },
        };
        return native_call::run(start, ctx.heap);
    }
    let collected = ctx.heap.alloc_array();
    let step = if iterable {
        native_call::for_each_value(source, ctx.heap, collecting(collected))
    } else {
        match source {
            Value::Object(id) => super::array_generic::read_array_like(id, ctx.heap, Box::new(|values, _| native_call::NativeStep::Done(values))),
            other => native_call::NativeStep::Done(super::array::array_from(&[other], ctx.heap)),
        }
    };
    if matches!(map_fn, Value::Undefined) {
        return native_call::run(step, ctx.heap);
    }
    // Collect first, then map each value with its index.
    let chained = chain_then(step, ctx.heap, Box::new(move |items, heap| {
        let values: Rc<[Value]> = match &items {
            Value::Array(id) => heap.array_elements(*id).map(|e| e.to_vec()).unwrap_or_default().into(),
            _ => Rc::from([]),
        };
        let count = values.len();
        Each {
            callee: map_fn,
            this_arg,
            count,
            held: {
                let values = values.clone();
                Some(Rc::new(move |out: &Vec<Value>, held: &mut Vec<Value>| {
                    held.extend(values.iter().cloned());
                    held.extend(out.iter().cloned());
                }))
            },
            args: Rc::new(move |_, _: &Vec<Value>, n| vec![values[n].clone(), index_value(n)]),
            step: Rc::new(|_, out: &mut Vec<Value>, _, value| {
                out.push(value);
                true
            }),
            finish: Rc::new(|heap, out| new_array(heap, out)),
        }
        .start(Vec::with_capacity(reserve(count)), heap)
    }));
    native_call::run(chained, ctx.heap)
}

/// Runs `step`, then hands its result to `next`.
pub(super) fn chain_then(step: native_call::NativeStep, heap: &mut Heap, next: native_call::NativeThen) -> native_call::NativeStep {
    match step {
        native_call::NativeStep::Done(value) => next(value, heap),
        native_call::NativeStep::Throw(thrown) => native_call::NativeStep::Throw(thrown),
        native_call::NativeStep::Call { callee, this_arg, args, then } => native_call::NativeStep::Call {
            callee,
            this_arg,
            args,
            then: Box::new(move |result, heap| {
                let step = then(result, heap);
                chain_then(step, heap, next)
            }),
        },
        native_call::NativeStep::Repeat { callee, this_arg, args, then } => native_call::NativeStep::Call {
            callee,
            this_arg,
            args,
            then: Box::new(move |result, heap| {
                let step = then.turn(result, heap);
                chain_then(step, heap, next)
            }),
        },
        native_call::NativeStep::Try { callee, this_arg, args, then, catch } => {
            // Either way the step goes on, `next` waits for both.
            let next = std::rc::Rc::new(std::cell::RefCell::new(Some(next)));
            let on_catch = next.clone();
            native_call::NativeStep::Try {
                callee,
                this_arg,
                args,
                then: Box::new(move |result, heap| {
                    let step = then(result, heap);
                    match next.borrow_mut().take() {
                        Some(next) => chain_then(step, heap, next),
                        None => step,
                    }
                }),
                catch: Box::new(move |thrown, heap| {
                    let step = catch(thrown, heap);
                    match on_catch.borrow_mut().take() {
                        Some(next) => chain_then(step, heap, next),
                        None => step,
                    }
                }),
            }
        }
        frozen @ native_call::NativeStep::Frozen { .. } => chain_then(frozen.opaque(), heap, next),
    }
}

/// Builds array literals and spread argument lists: appends one value.
pub fn append_one(args: &[Value], heap: &mut Heap) -> Value {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if let Value::Array(id) = target {
        heap.array_push(id, args.get(1).cloned().unwrap_or(Value::Undefined));
    }
    target
}

/// Appends everything `...value` yields, for any iterable.
/// Adds the elements of an array to another, without asking it to iterate.
pub fn append_elements(args: &[Value], heap: &mut Heap) -> Value {
    if let (Some(Value::Array(into)), Some(Value::Array(from))) = (args.first(), args.get(1)) {
        let elements = heap.array_elements(*from).map(<[Value]>::to_vec).unwrap_or_default();
        heap.array_push_values(*into, &elements);
    }
    args.first().cloned().unwrap_or(Value::Undefined)
}

pub fn append_spread(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let Value::Array(id) = target else {
        return Ok(target);
    };
    let source = args.get(1).cloned().unwrap_or(Value::Undefined);
    if matches!(source, Value::Undefined | Value::Null) {
        // The optional third argument is the spread expression's source text.
        let text = match args.get(2) {
            Some(Value::String(name)) => name.to_string(),
            _ => source.to_string().into(),
        };
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from(format!("{text} is not iterable")))],
            ctx.heap,
        )));
    }
    if let Value::Array(from) = source
        && ctx.heap.append_plain(id, from)
    {
        return Ok(target);
    }
    let step = native_call::for_each_value(source, ctx.heap, collecting(id));
    native_call::run(step, ctx.heap)
}

/// A walk that appends every value to the array `into` and finishes with it.
pub(super) fn collecting(into: usize) -> native_call::Items {
    native_call::Items::new(
        vec![Value::Array(into)],
        |heap, state, value| {
            if let Some(Value::Array(into)) = state.first() {
                heap.array_push(*into, value);
            }
            Ok(())
        },
        |_, state| state.into_iter().next().unwrap_or(Value::Undefined),
    )
}

/// `Array.from(iterable, mapFn)` once the iterator is known: maps each value as it is
/// taken from the iterator, and closes the iterator when the mapping function throws.
fn from_iterator_mapped(iterator: Value, map_fn: Value, this_arg: Value, collected: usize, index: usize, heap: &mut Heap) -> NativeStep {
    let next = crate::vm::props::resolve_get_prop(&iterator, "next", None, heap);
    if !is_callable_value(&next, heap) {
        return NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("iterator.next is not a function".to_string()))], heap));
    }
    let on_throw = iterator.clone();
    NativeStep::Call {
        callee: next,
        this_arg: iterator,
        args: Vec::new(),
        then: Box::new(move |result, heap| {
            let Value::Object(result_id) = result else {
                return NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("iterator result is not an object".to_string()))], heap));
            };
            if is_truthy(&heap.get_prop(result_id, "done")) {
                return NativeStep::Done(Value::Array(collected));
            }
            let value = heap.get_prop(result_id, "value");
            let resume = on_throw.clone();
            NativeStep::Try {
                callee: map_fn.clone(),
                this_arg: this_arg.clone(),
                args: vec![value, Value::Int(index as i32)],
                then: Box::new(move |mapped, heap| {
                    heap.array_push(collected, mapped);
                    from_iterator_mapped(resume, map_fn, this_arg, collected, index + 1, heap)
                }),
                catch: Box::new(move |thrown, heap| native_call::close_iterator(on_throw, thrown, heap)),
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use crate::realm::probe::{run, stressed};

    const CHURN: &str = "const churn = () => { let k; for (let i = 0; i < 40; i++) k = [i, { i }]; return k; };";

    fn same(body: &str, expected: &str) {
        assert_eq!(run(&format!("{CHURN} {body}")).0, expected);
    }

    #[test]
    fn callbacks_keep_what_they_hold_across_collections() {
        same("const out = [{ n: 1 }, { n: 2 }, { n: 3 }].map(x => { churn(); return { v: x.n }; }); return out.map(o => o.v);", "1,2,3");
        same("const a = [{ n: 1 }, { n: 2 }, { n: 3 }]; return a.filter(x => { x = null; churn(); return true; }).map(o => o.n);", "1,2,3");
        same("let a = [3, 1, 2].map(n => ({ n })); a.sort((p, q) => { churn(); return p.n - q.n; }); return a.map(o => o.n);", "1,2,3");
        same("return [1, 2, 3].reduce((acc, n) => { churn(); return { sum: acc.sum + n }; }, { sum: 0 }).sum;", "6");
        same("return Array.from([1, 2, 3], n => { churn(); return { n }; }).map(o => o.n);", "1,2,3");
        same("return JSON.stringify(JSON.parse('{\"a\":[1,{\"b\":2}],\"c\":3}', (k, v) => { churn(); return typeof v === 'number' ? v * 2 : v; }));", "{\"a\":[2,{\"b\":4}],\"c\":6}");
        same("return 'abcabc'.replace(/b/g, m => { churn(); return '[' + m + ']'; });", "a[b]ca[b]c");
        same("return JSON.stringify({ a: [{ toJSON() { churn(); return { x: 1 }; } }, { get g() { churn(); return [2]; } }], b: { c: 3 } }, (k, v) => { churn(); return v; });", "{\"a\":[{\"x\":1},{\"g\":[2]}],\"b\":{\"c\":3}}");
        same("return Reflect.apply((a, b) => { churn(); return a + b; }, null, [1, 2]);", "3");
        same("return [[1, 2], [3]].flatMap(x => { churn(); return x; }).join('');", "123");
    }

    #[test]
    fn map_and_set_for_each_survive_collections_and_deletes() {
        same("const m = new Map(); for (let i = 0; i < 10; i++) m.set(i, { i }); const seen = []; \
            m.forEach((v, k) => { churn(); seen.push(v.i); if (k < 5) { m.delete(k + 1); m.delete(k + 2); } if (k === 3) m.set(20, { i: 20 }); }); return seen;", "0,3,6,7,8,9,20");
        same("const m = new Map(); for (let i = 0; i < 40; i++) m.set(i, { i }); const seen = []; \
            m.forEach(v => { if (v.i === 0) for (let k = 1; k <= 30; k++) m.delete(k); churn(); seen.push(v.i); }); return seen.join('.');", "0.31.32.33.34.35.36.37.38.39");
        same("const s = new Set([1, 2, 3, 4]); const seen = []; \
            s.forEach(v => { churn(); seen.push(v); if (v === 1) s.delete(2); if (v === 3) s.add(9); }); return seen;", "1,3,4,9");
    }

    #[test]
    fn a_sorted_temporary_array_is_not_freed_by_its_comparator() {
        let body = "let bad = 0; for (let r = 0; r < 200; r++) { const n = r % 7 + 2; \
            const a = Array.from({ length: n }, (_, i) => n - i).sort((x, y) => { churn(); return x - y; }); \
            const z = []; for (let i = 0; i < 60; i++) z.push([i, 'z']); \
            if (a.length !== n || a[0] !== 1 || new Set([a, ...z]).size !== 61) bad++; } return bad;";
        same(body, "0");
    }

    #[test]
    fn a_callback_loop_frees_its_garbage() {
        if stressed() {
            return;
        }
        let made = run("let s = 0; [1].forEach(() => { for (let i = 0; i < 400000; i++) { const k = [i]; k.push({ i }); s += k.length; } }); return s;").1;
        assert!(made < 200_000, "{made}");
    }

    #[test]
    fn subtracting_comparators_sort_like_any_other() {
        let (printed, _) = crate::realm::probe::run(
            "const by = [(a, b) => a - b, (a, b) => b - a, (a, b) => a.n - b.n], slow = by.map(f => (a, b) => (0, f(a, b)));
            const numbers = [5, , 1.5, undefined, -3, 5, Infinity, 0], rows = [3, 1, 2, 1, 3].map((n, i) => ({ n, i })); let reads = 0;
            const same = (list, i) => JSON.stringify(list.slice().sort(by[i])) === JSON.stringify(list.slice().sort(slow[i]));
            const out = [same(numbers, 0), same(numbers, 1), same(rows, 2), same(['10', '9'], 0)];
            [{ get n() { reads++; return 1; } }, { n: 0 }].sort(by[2]); return [...out, reads > 0].join();",
        );
        assert_eq!(printed, "true,true,true,true,true");
    }
}
