//! The callback and search methods of `Array.prototype` on a receiver whose elements may be
//! accessors: each index is tested and read when the method reaches it, as the spec does.
use super::native_call::{NativeStep, Turns};
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, strict_eq, to_number};
use crate::runtime::{Heap, JsStr, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Method {
    ForEach,
    Map,
    Filter,
    Some,
    Every,
    Reduce,
    ReduceRight,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
    IndexOf,
    LastIndexOf,
    Includes,
}

impl Method {
    pub(super) fn named(name: &str) -> Option<Method> {
        Some(match name {
            "forEach" => Method::ForEach,
            "map" => Method::Map,
            "filter" => Method::Filter,
            "some" => Method::Some,
            "every" => Method::Every,
            "reduce" => Method::Reduce,
            "reduceRight" => Method::ReduceRight,
            "find" => Method::Find,
            "findIndex" => Method::FindIndex,
            "findLast" => Method::FindLast,
            "findLastIndex" => Method::FindLastIndex,
            "indexOf" => Method::IndexOf,
            "lastIndexOf" => Method::LastIndexOf,
            "includes" => Method::Includes,
            _ => return None,
        })
    }

    fn backwards(self) -> bool {
        matches!(self, Method::ReduceRight | Method::FindLast | Method::FindLastIndex | Method::LastIndexOf)
    }

    fn searches(self) -> bool {
        matches!(self, Method::IndexOf | Method::LastIndexOf | Method::Includes)
    }

    fn skips_absent(self) -> bool {
        !matches!(self, Method::Find | Method::FindIndex | Method::FindLast | Method::FindLastIndex | Method::Includes)
    }

    fn name(self) -> &'static str {
        match self {
            Method::ForEach => "forEach",
            Method::Map => "map",
            Method::Filter => "filter",
            Method::Some => "some",
            Method::Every => "every",
            Method::Reduce => "reduce",
            Method::ReduceRight => "reduceRight",
            Method::Find => "find",
            Method::FindIndex => "findIndex",
            Method::FindLast => "findLast",
            Method::FindLastIndex => "findLastIndex",
            Method::IndexOf => "indexOf",
            Method::LastIndexOf => "lastIndexOf",
            Method::Includes => "includes",
        }
    }
}

enum Fetched {
    Absent,
    Value(Value),
    Getter(Value),
}

fn fetch(receiver: &Value, index: usize, heap: &Heap) -> Fetched {
    let key = index.to_string();
    match receiver {
        Value::Array(id) => {
            if index < heap.array_len(*id) && !heap.array_is_hole(*id, index) {
                return match heap.array_accessor(*id, index) {
                    Some((getter, _)) => Fetched::Getter(getter),
                    None => Fetched::Value(heap.array_elements(*id).and_then(|elements| elements.get(index).cloned()).unwrap_or(Value::Undefined)),
                };
            }
            let Some(proto) = heap.setter_holder(receiver, "") else { return Fetched::Absent };
            fetch_object(proto, &key, heap)
        }
        Value::Object(id) => fetch_object(*id, &key, heap),
        _ => Fetched::Absent,
    }
}

fn fetch_object(id: usize, key: &str, heap: &Heap) -> Fetched {
    if !heap.object_has_property(id, key) {
        return Fetched::Absent;
    }
    match heap.accessor_getter(id, key) {
        Some(getter) => Fetched::Getter(getter),
        None => Fetched::Value(heap.get_prop(id, key)),
    }
}

struct Lazy {
    method: Method,
    receiver: Value,
    callback: Value,
    this_arg: Value,
    search: Value,
    length: usize,
    visited: usize,
    accumulator: Option<Value>,
    kept: Vec<Value>,
    mapped: Vec<Option<Value>>,
}

enum Pending {
    Read(Box<Lazy>, usize),
    Called(Box<Lazy>, usize, Value),
}

impl Lazy {
    fn index(&self) -> usize {
        if self.method.backwards() { self.length - 1 - self.visited } else { self.visited }
    }

    fn advance(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        while self.visited < self.length {
            let index = self.index();
            match fetch(&self.receiver, index, heap) {
                Fetched::Absent if self.method.skips_absent() => self.visited += 1,
                Fetched::Absent => return self.arrived(index, Value::Undefined, heap),
                Fetched::Value(value) => return self.arrived(index, value, heap),
                Fetched::Getter(getter) if matches!(getter, Value::Undefined) => return self.arrived(index, Value::Undefined, heap),
                Fetched::Getter(getter) => {
                    let this = self.receiver.clone();
                    return NativeStep::Repeat { callee: getter, this_arg: this, args: Vec::new(), then: Box::new(Pending::Read(self, index)) };
                }
            }
        }
        self.finish(heap)
    }

    fn arrived(mut self: Box<Self>, index: usize, value: Value, heap: &mut Heap) -> NativeStep {
        let method = self.method;
        if method.searches() {
            let found = if method == Method::Includes { strict_eq(&value, &self.search) || (is_nan(&value) && is_nan(&self.search)) } else { strict_eq(&value, &self.search) };
            if found {
                return NativeStep::Done(match method {
                    Method::Includes => Value::Bool(true),
                    _ => number(index),
                });
            }
            self.visited += 1;
            return self.advance(heap);
        }
        if matches!(method, Method::Reduce | Method::ReduceRight) && self.accumulator.is_none() {
            self.accumulator = Some(value);
            self.visited += 1;
            return self.advance(heap);
        }
        let args = match &self.accumulator {
            Some(accumulator) if matches!(method, Method::Reduce | Method::ReduceRight) => vec![accumulator.clone(), value.clone(), number(index), self.receiver.clone()],
            _ => vec![value.clone(), number(index), self.receiver.clone()],
        };
        let (callee, this_arg) = (self.callback.clone(), self.this_arg.clone());
        NativeStep::Repeat { callee, this_arg, args, then: Box::new(Pending::Called(self, index, value)) }
    }

    fn called(mut self: Box<Self>, index: usize, value: Value, result: Value, heap: &mut Heap) -> NativeStep {
        self.visited += 1;
        match self.method {
            Method::ForEach => {}
            Method::Map => {
                if self.mapped.len() < self.length {
                    self.mapped.resize(self.length, None);
                }
                self.mapped[index] = Some(result);
            }
            Method::Filter => {
                if is_truthy(&result) {
                    self.kept.push(value);
                }
            }
            Method::Some if is_truthy(&result) => return NativeStep::Done(Value::Bool(true)),
            Method::Every if !is_truthy(&result) => return NativeStep::Done(Value::Bool(false)),
            Method::Find | Method::FindLast if is_truthy(&result) => return NativeStep::Done(value),
            Method::FindIndex | Method::FindLastIndex if is_truthy(&result) => return NativeStep::Done(number(index)),
            Method::Reduce | Method::ReduceRight => self.accumulator = Some(result),
            _ => {}
        }
        self.advance(heap)
    }

    fn finish(self: Box<Self>, heap: &mut Heap) -> NativeStep {
        NativeStep::Done(match self.method {
            Method::ForEach => Value::Undefined,
            Method::Map => {
                let mut mapped = self.mapped;
                mapped.resize(self.length, None);
                let id = heap.alloc_array();
                let values = mapped.iter().map(|slot| slot.clone().unwrap_or(Value::Undefined)).collect();
                heap.array_splice(id, values);
                for (index, slot) in mapped.iter().enumerate() {
                    if slot.is_none() {
                        heap.array_mark_hole(id, index);
                    }
                }
                Value::Array(id)
            }
            Method::Filter => {
                let id = heap.alloc_array();
                heap.array_splice(id, self.kept);
                Value::Array(id)
            }
            Method::Some => Value::Bool(false),
            Method::Every => Value::Bool(true),
            Method::Find | Method::FindLast => Value::Undefined,
            Method::FindIndex | Method::FindLastIndex | Method::IndexOf | Method::LastIndexOf => Value::Int(-1),
            Method::Includes => Value::Bool(false),
            Method::Reduce | Method::ReduceRight => match self.accumulator {
                Some(value) => value,
                None => {
                    let message = "Reduce of empty array with no initial value".to_string();
                    return NativeStep::Throw(error::type_error(&[Value::String(JsStr::from(message))], heap));
                }
            },
        })
    }

    fn held(&self, out: &mut Vec<Value>) {
        out.extend([self.receiver.clone(), self.callback.clone(), self.this_arg.clone(), self.search.clone()]);
        out.extend(self.accumulator.iter().cloned());
        out.extend(self.kept.iter().cloned());
        out.extend(self.mapped.iter().flatten().cloned());
    }
}

fn number(index: usize) -> Value {
    i32::try_from(index).map(Value::Int).unwrap_or(Value::Number(index as f64))
}

fn is_nan(value: &Value) -> bool {
    matches!(value, Value::Number(n) if n.is_nan())
}

impl Turns for Pending {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        match *self {
            Pending::Read(lazy, index) => lazy.arrived(index, result, heap),
            Pending::Called(lazy, index, value) => lazy.called(index, value, result, heap),
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        match self {
            Pending::Read(lazy, _) => lazy.held(out),
            Pending::Called(lazy, _, value) => {
                lazy.held(out);
                out.push(value.clone());
            }
        }
        true
    }
}

fn type_error(heap: &mut Heap, message: String) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message))], heap))
}

pub(super) fn run(method: Method, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let length = match &receiver {
        Value::Array(id) => heap.array_len(*id),
        Value::Object(id) => {
            let length = to_number(&heap.get_prop(*id, "length"));
            if length.is_finite() && length > 0.0 { length.min(9_007_199_254_740_991.0) as usize } else { 0 }
        }
        _ => 0,
    };
    let (callback, this_arg, search, accumulator) = if method.searches() {
        (Value::Undefined, Value::Undefined, args.get(1).cloned().unwrap_or(Value::Undefined), None)
    } else {
        let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
        if !is_callable_value(&callback, heap) {
            return Err(type_error(heap, format!("Array.prototype.{}: callback is not a function", method.name())));
        }
        let accumulator = if matches!(method, Method::Reduce | Method::ReduceRight) { args.get(2).cloned() } else { None };
        let this_arg = if matches!(method, Method::Reduce | Method::ReduceRight) { Value::Undefined } else { args.get(2).cloned().unwrap_or(Value::Undefined) };
        (callback, this_arg, Value::Undefined, accumulator)
    };
    let mut lazy = Box::new(Lazy { method, receiver, callback, this_arg, search, length, visited: 0, accumulator, kept: Vec::new(), mapped: Vec::new() });
    if method.searches() {
        let from = args.get(2).map(to_number).unwrap_or(if method == Method::LastIndexOf { f64::INFINITY } else { 0.0 });
        let from = if from.is_nan() { 0.0 } else { from.trunc() };
        let size = length as f64;
        if method == Method::LastIndexOf {
            let last = if args.len() > 2 { if from < 0.0 { size + from } else { from.min(size - 1.0) } } else { size - 1.0 };
            if last < 0.0 {
                return Ok(Value::Int(-1));
            }
            lazy.visited = length - 1 - last as usize;
        } else {
            let first = if from < 0.0 { (size + from).max(0.0) } else { from };
            if first >= size {
                return Ok(if method == Method::Includes { Value::Bool(false) } else { Value::Int(-1) });
            }
            lazy.visited = first as usize;
        }
    }
    let step = lazy.advance(heap);
    super::native_call::run(step, heap)
}
