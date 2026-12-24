//! The native half of the WebAssembly JavaScript API.
//!
//! The `WebAssembly` object itself is written in JavaScript (see
//! `wasm_prelude.js`) on top of these primitives. Values cross the boundary
//! as tagged pairs `[tag, value]`: tag 0 i32 (number), 1 i64 (BigInt),
//! 2 f32 (number), 3 f64 (number), 4 reference (null or a function address).
use crate::runtime::JsStr;

use super::{BuiltinContext, BuiltinError};
use crate::runtime::Value;
use crate::wasm::decode::{ExportKind, ImportDesc, Limits, ValType};
use crate::wasm::exec::{ExternVal, GlobalInst, InstantiateError, Outcome, TableInst};
use crate::wasm::numeric::Val;

type Result<T> = std::result::Result<T, BuiltinError>;

fn tag_of(ty: ValType) -> i32 {
    match ty {
        ValType::I32 => 0,
        ValType::I64 => 1,
        ValType::F32 => 2,
        ValType::F64 => 3,
        ValType::FuncRef => 4,
        ValType::ExternRef => 5,
    }
}

fn type_of_tag(tag: i32) -> ValType {
    match tag {
        0 => ValType::I32,
        1 => ValType::I64,
        2 => ValType::F32,
        3 => ValType::F64,
        5 => ValType::ExternRef,
        _ => ValType::FuncRef,
    }
}

fn number(value: &Value) -> f64 {
    match value {
        Value::Int(n) => *n as f64,
        Value::Number(n) => *n,
        Value::Bool(b) => *b as i32 as f64,
        _ => f64::NAN,
    }
}

fn int(value: &Value) -> i64 {
    match value {
        Value::Int(n) => *n as i64,
        Value::Number(n) if n.is_finite() => *n as i64,
        Value::BigInt(text) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

fn elements(value: &Value, heap: &crate::runtime::Heap) -> Vec<Value> {
    match value {
        Value::Array(id) => heap.array_elements(*id).map(<[Value]>::to_vec).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn array(heap: &mut crate::runtime::Heap, items: Vec<Value>) -> Value {
    let id = heap.alloc_array();
    for item in items {
        heap.array_push(id, item);
    }
    Value::Array(id)
}

/// A tagged value from the JavaScript side.
fn val_of(item: &Value, heap: &crate::runtime::Heap) -> Val {
    let parts = elements(item, heap);
    let tag = parts.first().map_or(0, int) as i32;
    let value = parts.get(1).cloned().unwrap_or(Value::Undefined);
    match tag {
        0 => Val::I32(int(&value) as i32),
        1 => Val::I64(int(&value)),
        2 => Val::F32((number(&value) as f32).to_bits()),
        3 => Val::F64(number(&value).to_bits()),
        _ => match value {
            Value::Int(n) => Val::Ref(Some(n as u32)),
            _ => Val::Ref(None),
        },
    }
}

/// A tagged value for the JavaScript side.
fn tagged(val: Val, heap: &mut crate::runtime::Heap) -> Value {
    let (tag, value) = match val {
        Val::I32(v) => (0, Value::Int(v)),
        Val::I64(v) => (1, Value::BigInt(v.to_string().into())),
        Val::F32(bits) => (2, Value::Number(f32::from_bits(bits) as f64)),
        Val::F64(bits) => (3, Value::Number(f64::from_bits(bits))),
        Val::Ref(None) => (4, Value::Null),
        Val::Ref(Some(addr)) => (4, Value::Int(addr as i32)),
    };
    array(heap, vec![Value::Int(tag), value])
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.to_string().into(),
        other => other.to_string(),
    }
}

/// The bytes of an ArrayBuffer or a typed array or DataView.
fn bytes_of(value: &Value, heap: &crate::runtime::Heap) -> Option<Vec<u8>> {
    let Value::Object(id) = value else { return None };
    if let Some(bytes) = heap.array_buffer_bytes(*id) {
        return Some(bytes.to_vec());
    }
    if let Some(view) = heap.typed_view(*id) {
        let bytes = heap.array_buffer_bytes(view.buffer)?;
        let end = view.offset + view.length * view.kind.size();
        return bytes.get(view.offset..end).map(<[u8]>::to_vec);
    }
    None
}

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

fn kind_name(kind: ExportKind) -> &'static str {
    match kind {
        ExportKind::Func => "function",
        ExportKind::Table => "table",
        ExportKind::Memory => "memory",
        ExportKind::Global => "global",
    }
}

/// `compile(bytes)`: a module handle, or the message of a CompileError.
pub fn compile(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let Some(bytes) = bytes_of(&arg(args, 0), ctx.heap) else {
        return Ok(Value::String("CompileError: argument must be an ArrayBuffer or a typed array".into()));
    };
    Ok(match ctx.heap.wasm.compile(&bytes) {
        Ok(handle) => Value::Int(handle as i32),
        Err(message) => Value::String(JsStr::from(format!("CompileError: {message}"))),
    })
}

/// `moduleInfo(handle)`: `[imports, exports]`, with imports as `[module, name, kind]`.
pub fn module_info(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let handle = int(&arg(args, 0)) as usize;
    let module = ctx.heap.wasm.modules[handle].clone();
    let mut imports = Vec::new();
    for import in &module.imports {
        let kind = match import.desc {
            ImportDesc::Func(_) => "function",
            ImportDesc::Table(_) => "table",
            ImportDesc::Memory(_) => "memory",
            ImportDesc::Global(_) => "global",
        };
        let mut entry = vec![Value::String(JsStr::from(import.module.clone())), Value::String(JsStr::from(import.name.clone())), Value::String(kind.into())];
        if let ImportDesc::Func(t) = import.desc {
            let ty = module.types[t as usize].clone();
            let params = ty.params.iter().map(|v| Value::Int(tag_of(*v))).collect();
            let results = ty.results.iter().map(|v| Value::Int(tag_of(*v))).collect();
            let params = array(ctx.heap, params);
            let results = array(ctx.heap, results);
            entry.push(params);
            entry.push(results);
        }
        imports.push(array(ctx.heap, entry));
    }
    let mut exports = Vec::new();
    for export in &module.exports {
        exports.push(array(ctx.heap, vec![Value::String(JsStr::from(export.name.clone())), Value::String(kind_name(export.kind).into())]));
    }
    let imports = array(ctx.heap, imports);
    let exports = array(ctx.heap, exports);
    Ok(array(ctx.heap, vec![imports, exports]))
}

/// `instantiate(handle, imports)`: an instance handle, or `"LinkError: ..."`,
/// `"CompileError: ..."`, or `"RuntimeError: ..."`. Imports are `[kind, address]`
/// pairs in import order (kind 0 function, 1 table, 2 memory, 3 global).
pub fn instantiate(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let handle = int(&arg(args, 0)) as usize;
    let mut externs = Vec::new();
    for pair in elements(&arg(args, 1), ctx.heap) {
        let parts = elements(&pair, ctx.heap);
        let kind = parts.first().map_or(0, int);
        let addr = parts.get(1).map_or(0, int) as usize;
        externs.push(match kind {
            0 => ExternVal::Func(addr),
            1 => ExternVal::Table(addr),
            2 => ExternVal::Memory(addr),
            _ => ExternVal::Global(addr),
        });
    }
    let mut store = std::mem::take(&mut ctx.heap.wasm);
    let result = store.instantiate(ctx.heap, handle, &externs);
    ctx.heap.wasm = store;
    Ok(match result {
        Ok(instance) => Value::Int(instance as i32),
        Err(InstantiateError::Link(message)) => Value::String(JsStr::from(format!("LinkError: {message}"))),
        Err(InstantiateError::Compile(message)) => Value::String(JsStr::from(format!("CompileError: {message}"))),
        Err(InstantiateError::Trap(trap)) => Value::String(JsStr::from(format!("RuntimeError: {trap}"))),
    })
}

/// `exports(instance)`: `[name, kind, address]` for each export, kind as above.
pub fn exports(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let instance = int(&arg(args, 0)) as usize;
    let list: Vec<(String, ExternVal)> = ctx.heap.wasm.instances[instance].exports.clone();
    let mut items = Vec::new();
    for (name, ext) in list {
        let (kind, addr) = match ext {
            ExternVal::Func(a) => (0, a),
            ExternVal::Table(a) => (1, a),
            ExternVal::Memory(a) => (2, a),
            ExternVal::Global(a) => (3, a),
        };
        items.push(array(ctx.heap, vec![Value::String(JsStr::from(name)), Value::Int(kind), Value::Int(addr as i32)]));
    }
    Ok(array(ctx.heap, items))
}

/// `funcType(address)`: `[paramTags, resultTags]`.
pub fn func_type(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let ty = ctx.heap.wasm.funcs[addr].ty.clone();
    let params = ty.params.iter().map(|t| Value::Int(tag_of(*t))).collect();
    let results = ty.results.iter().map(|t| Value::Int(tag_of(*t))).collect();
    let params = array(ctx.heap, params);
    let results = array(ctx.heap, results);
    Ok(array(ctx.heap, vec![params, results]))
}

/// `hostFunction(id, paramTags, resultTags)`: the address of a host function.
pub fn host_function(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let id = int(&arg(args, 0)) as u32;
    let params = elements(&arg(args, 1), ctx.heap).iter().map(|v| type_of_tag(int(v) as i32)).collect();
    let results = elements(&arg(args, 2), ctx.heap).iter().map(|v| type_of_tag(int(v) as i32)).collect();
    let addr = ctx.heap.wasm.add_host_function(id, crate::wasm::decode::FuncType { params, results });
    Ok(Value::Int(addr as i32))
}

/// `start(address, args)`: a call handle for `args` (tagged values).
pub fn start(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let values: Vec<Val> = elements(&arg(args, 1), ctx.heap).iter().map(|v| val_of(v, ctx.heap)).collect();
    let handle = ctx.heap.wasm.start_call(addr, &values);
    Ok(Value::Int(handle as i32))
}

/// `run(call)`: `[0, results]`, `[1, trap message]`, or `[2, hostId, args]`.
pub fn run(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let handle = int(&arg(args, 0)) as usize;
    let Some(mut exec) = ctx.heap.wasm.executions[handle].take() else {
        return Ok(array(ctx.heap, vec![Value::Int(1), Value::String("call already finished".into())]));
    };
    let mut store = std::mem::take(&mut ctx.heap.wasm);
    let outcome = exec.run(&mut store, ctx.heap);
    ctx.heap.wasm = store;
    match outcome {
        Outcome::Done(values) => {
            let items: Vec<Value> = values.into_iter().map(|v| tagged(v, ctx.heap)).collect();
            let results = array(ctx.heap, items);
            Ok(array(ctx.heap, vec![Value::Int(0), results]))
        }
        Outcome::Trap(trap) => Ok(array(ctx.heap, vec![Value::Int(1), Value::String(JsStr::from(trap.to_string()))])),
        Outcome::Host { host, args } => {
            ctx.heap.wasm.executions[handle] = Some(exec);
            let items: Vec<Value> = args.into_iter().map(|v| tagged(v, ctx.heap)).collect();
            let args = array(ctx.heap, items);
            Ok(array(ctx.heap, vec![Value::Int(2), Value::Int(host as i32), args]))
        }
    }
}

/// `resume(call, results)`: continues a call that waits for a host function.
pub fn resume(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let handle = int(&arg(args, 0)) as usize;
    let values: Vec<Val> = elements(&arg(args, 1), ctx.heap).iter().map(|v| val_of(v, ctx.heap)).collect();
    if let Some(exec) = ctx.heap.wasm.executions[handle].as_mut() {
        exec.resume(values);
    }
    Ok(Value::Undefined)
}

/// `memoryNew(initial, maximum)`: a memory address (maximum -1 for none).
pub fn memory_new(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let min = int(&arg(args, 0)) as u32;
    let max = int(&arg(args, 1));
    let limits = Limits { min, max: (max >= 0).then_some(max as u32) };
    let mut store = std::mem::take(&mut ctx.heap.wasm);
    let addr = store.new_memory(ctx.heap, limits);
    ctx.heap.wasm = store;
    Ok(Value::Int(addr as i32))
}

/// `memoryBuffer(address)`: the current ArrayBuffer of a memory.
pub fn memory_buffer(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    Ok(Value::Object(ctx.heap.wasm.memory_buffer(addr)))
}

/// `memoryGrow(address, delta)`: the old page count, or -1.
pub fn memory_grow(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let delta = int(&arg(args, 1)) as u32;
    let mut store = std::mem::take(&mut ctx.heap.wasm);
    let old = store.grow_memory(ctx.heap, addr, delta);
    ctx.heap.wasm = store;
    Ok(Value::Int(old))
}

/// `tableNew(elemTag, initial, maximum)`: a table address.
pub fn table_new(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let elem = type_of_tag(int(&arg(args, 0)) as i32);
    let min = int(&arg(args, 1)) as usize;
    let max = int(&arg(args, 2));
    ctx.heap.wasm.tables.push(TableInst { elem, elements: vec![Val::Ref(None); min], max: (max >= 0).then_some(max as u32) });
    Ok(Value::Int((ctx.heap.wasm.tables.len() - 1) as i32))
}

/// `tableLength(address)`.
pub fn table_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    Ok(Value::Int(ctx.heap.wasm.tables[addr].elements.len() as i32))
}

/// `tableGet(address, index)`: a tagged reference, or undefined when out of range.
pub fn table_get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let index = int(&arg(args, 1)) as usize;
    let elem = ctx.heap.wasm.tables[addr].elem;
    match ctx.heap.wasm.tables[addr].elements.get(index).copied() {
        // A reference comes back tagged with the table's element type.
        Some(Val::Ref(reference)) => {
            let value = reference.map_or(Value::Null, |a| Value::Int(a as i32));
            Ok(array(ctx.heap, vec![Value::Int(tag_of(elem)), value]))
        }
        Some(v) => Ok(tagged(v, ctx.heap)),
        None => Ok(Value::Undefined),
    }
}

/// `tableSet(address, index, tagged)`: false when out of range.
pub fn table_set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let index = int(&arg(args, 1)) as usize;
    let v = val_of(&arg(args, 2), ctx.heap);
    match ctx.heap.wasm.tables[addr].elements.get_mut(index) {
        Some(slot) => {
            *slot = v;
            Ok(Value::Bool(true))
        }
        None => Ok(Value::Bool(false)),
    }
}

/// `tableGrow(address, delta, tagged)`: the old length, or -1.
pub fn table_grow(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let delta = int(&arg(args, 1)) as u32;
    let init = val_of(&arg(args, 2), ctx.heap);
    let table = &mut ctx.heap.wasm.tables[addr];
    let old = table.elements.len() as u32;
    let max = table.max.unwrap_or(u32::MAX);
    if old.checked_add(delta).is_some_and(|n| n <= max) {
        table.elements.resize((old + delta) as usize, init);
        Ok(Value::Int(old as i32))
    } else {
        Ok(Value::Int(-1))
    }
}

/// `globalNew(tag, mutable, tagged)`: a global address.
pub fn global_new(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let ty = type_of_tag(int(&arg(args, 0)) as i32);
    let mutable = matches!(arg(args, 1), Value::Bool(true));
    let value = val_of(&arg(args, 2), ctx.heap);
    ctx.heap.wasm.globals.push(GlobalInst { ty, mutable, value });
    Ok(Value::Int((ctx.heap.wasm.globals.len() - 1) as i32))
}

/// `globalGet(address)`: `[tag, mutable, tagged]`.
pub fn global_get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let global = ctx.heap.wasm.globals[addr].clone();
    let value = tagged(global.value, ctx.heap);
    Ok(array(ctx.heap, vec![Value::Int(tag_of(global.ty)), Value::Bool(global.mutable), value]))
}

/// `globalSet(address, tagged)`.
pub fn global_set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value> {
    let addr = int(&arg(args, 0)) as usize;
    let value = val_of(&arg(args, 1), ctx.heap);
    ctx.heap.wasm.globals[addr].value = value;
    Ok(Value::Undefined)
}
