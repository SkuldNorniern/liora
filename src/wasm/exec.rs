//! The WebAssembly store, instantiation, and the interpreter.
//!
//! Memories own their bytes as the heap's `ArrayBuffer`s, so a
//! `WebAssembly.Memory` buffer and the wasm code see the same bytes. Execution
//! is resumable: calling an imported host function returns [`Outcome::Host`]
//! and the host answers with [`Execution::resume`], so a JavaScript callback
//! never needs to re-enter the interpreter.

use super::compile::{Compiled, Op, compile_function, function_type_indices};
use super::decode::{ConstOp, DataMode, ElemMode, ExportKind, FuncType, ImportDesc, Limits, Module, ValType};
use super::numeric::{Trap, Val, numeric, trunc_saturating};
use crate::runtime::Heap;
use std::rc::Rc;

pub const PAGE_SIZE: usize = 65536;
/// The most pages a memory may grow to here (1 GiB).
pub const MAX_PAGES: u32 = 16384;
const MAX_FRAMES: usize = 10_000;

/// An external value: what an import or export refers to, as a store address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternVal {
    Func(usize),
    Table(usize),
    Memory(usize),
    Global(usize),
}

#[derive(Debug, Clone)]
pub enum FuncKind {
    /// A function defined by a module: instance and index in its code.
    Wasm { instance: usize, code: usize },
    /// A host function, identified by the host's id.
    Host(u32),
}

#[derive(Debug, Clone)]
pub struct FuncInst {
    pub kind: FuncKind,
    pub ty: FuncType,
}

#[derive(Debug, Clone)]
pub struct TableInst {
    pub elem: ValType,
    pub elements: Vec<Val>,
    pub max: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct MemInst {
    /// The heap `ArrayBuffer` holding the bytes; replaced when the memory grows.
    pub buffer: usize,
    pub max: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct GlobalInst {
    pub ty: ValType,
    pub mutable: bool,
    pub value: Val,
}

#[derive(Debug, Clone)]
pub struct Instance {
    pub module: Rc<Module>,
    pub code: Vec<Rc<Compiled>>,
    pub funcs: Vec<usize>,
    pub tables: Vec<usize>,
    pub memories: Vec<usize>,
    pub globals: Vec<usize>,
    pub elems: Vec<usize>,
    pub datas: Vec<usize>,
    pub exports: Vec<(String, ExternVal)>,
}

/// Everything instantiated so far. Addresses index these vectors.
#[derive(Default)]
pub struct Store {
    pub funcs: Vec<FuncInst>,
    pub tables: Vec<TableInst>,
    pub memories: Vec<MemInst>,
    pub globals: Vec<GlobalInst>,
    /// Element segments, `None` once dropped.
    pub elems: Vec<Option<Vec<Val>>>,
    /// Data segments, `None` once dropped.
    pub datas: Vec<Option<Vec<u8>>>,
    pub instances: Vec<Instance>,
    /// Validated modules, by handle.
    pub modules: Vec<Rc<Module>>,
    /// Calls in progress, by handle (`None` once finished).
    pub executions: Vec<Option<Execution>>,
}

/// Why instantiation failed.
#[derive(Debug, Clone, PartialEq)]
pub enum InstantiateError {
    /// An import is missing or of the wrong kind or type.
    Link(String),
    /// The module is invalid.
    Compile(String),
    /// Initialization (segments or the start function) trapped.
    Trap(Trap),
}

fn const_value(store: &Store, funcs: &[usize], globals: &[usize], op: &ConstOp) -> Val {
    match *op {
        ConstOp::I32(v) => Val::I32(v),
        ConstOp::I64(v) => Val::I64(v),
        ConstOp::F32(v) => Val::F32(v),
        ConstOp::F64(v) => Val::F64(v),
        ConstOp::RefNull(_) => Val::Ref(None),
        ConstOp::RefFunc(f) => Val::Ref(Some(funcs[f as usize] as u32)),
        ConstOp::GlobalGet(g) => store.globals[globals[g as usize]].value,
    }
}

/// The bytes of a memory's current buffer.
fn memory_bytes<'h>(heap: &'h mut Heap, store: &Store, memory: usize) -> &'h mut Vec<u8> {
    heap.array_buffer_bytes_mut(store.memories[memory].buffer).expect("a memory's buffer exists")
}

impl Store {
    /// Validates `bytes` and records the module; returns its handle.
    pub fn compile(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let module = super::decode::decode(bytes).map_err(|e| e.to_string())?;
        // Validate every body now, so instantiation cannot fail on a body.
        let type_indices = function_type_indices(&module);
        let imported = type_indices.len() - module.funcs.len();
        let table_types: Vec<ValType> = module.imports.iter().filter_map(|i| match i.desc { ImportDesc::Table(t) => Some(t.elem), _ => None }).chain(module.tables.iter().map(|t| t.elem)).collect();
        let globals: Vec<(ValType, bool)> = module.imports.iter().filter_map(|i| match i.desc { ImportDesc::Global(g) => Some((g.ty, g.mutable)), _ => None }).chain(module.globals.iter().map(|g| (g.ty.ty, g.ty.mutable))).collect();
        let memory_count = module.memories.len() + module.imports.iter().filter(|i| matches!(i.desc, ImportDesc::Memory(_))).count();
        let env = super::compile::FuncEnv {
            module: &module,
            func_types: &type_indices,
            table_types: &table_types,
            memory_count,
            globals: &globals,
            elem_count: module.elems.len(),
            data_count: Some(module.datas.len() as u32),
        };
        for (i, code) in module.codes.iter().enumerate() {
            compile_function(&env, imported + i, &code.locals, &module.bytes[code.body.clone()]).map_err(|e| e.to_string())?;
        }
        self.modules.push(Rc::new(module));
        Ok(self.modules.len() - 1)
    }

    /// Creates an instance of module `module` (a handle from [`Store::compile`])
    /// with its imports, in import order.
    pub fn instantiate(&mut self, heap: &mut Heap, module: usize, imports: &[ExternVal]) -> Result<usize, InstantiateError> {
        let module = self.modules[module].clone();
        let import_descs: Vec<&ImportDesc> = module.imports.iter().map(|i| &i.desc).collect();
        if imports.len() != import_descs.len() {
            return Err(InstantiateError::Link(format!("expected {} imports, got {}", import_descs.len(), imports.len())));
        }
        for (i, (desc, ext)) in import_descs.iter().zip(imports).enumerate() {
            let ok = matches!(
                (desc, ext),
                (ImportDesc::Func(_), ExternVal::Func(_))
                    | (ImportDesc::Table(_), ExternVal::Table(_))
                    | (ImportDesc::Memory(_), ExternVal::Memory(_))
                    | (ImportDesc::Global(_), ExternVal::Global(_))
            );
            if !ok {
                return Err(InstantiateError::Link(format!("import {i} has the wrong kind")));
            }
        }

        let instance_index = self.instances.len();
        let mut funcs = Vec::new();
        let mut tables = Vec::new();
        let mut memories = Vec::new();
        let mut globals = Vec::new();
        for ext in imports {
            match *ext {
                ExternVal::Func(a) => funcs.push(a),
                ExternVal::Table(a) => tables.push(a),
                ExternVal::Memory(a) => memories.push(a),
                ExternVal::Global(a) => globals.push(a),
            }
        }

        let type_indices = function_type_indices(&module);
        let imported_funcs = funcs.len();
        let table_types: Vec<ValType> = imports.iter().filter_map(|e| match *e { ExternVal::Table(a) => Some(self.tables[a].elem), _ => None }).chain(module.tables.iter().map(|t| t.elem)).collect();
        let global_types: Vec<(ValType, bool)> = imports.iter().filter_map(|e| match *e { ExternVal::Global(a) => Some((self.globals[a].ty, self.globals[a].mutable)), _ => None }).chain(module.globals.iter().map(|g| (g.ty.ty, g.ty.mutable))).collect();
        let memory_count = memories.len() + module.memories.len();
        let mut compiled = Vec::with_capacity(module.codes.len());
        {
            let env = super::compile::FuncEnv {
                module: &module,
                func_types: &type_indices,
                table_types: &table_types,
                memory_count,
                globals: &global_types,
                elem_count: module.elems.len(),
                data_count: Some(module.datas.len() as u32),
            };
            for (i, code) in module.codes.iter().enumerate() {
                let c = compile_function(&env, imported_funcs + i, &code.locals, &module.bytes[code.body.clone()])
                    .map_err(|e| InstantiateError::Compile(e.to_string()))?;
                compiled.push(Rc::new(c));
            }
        }
        for (i, &t) in module.funcs.iter().enumerate() {
            let addr = self.funcs.len();
            self.funcs.push(FuncInst { kind: FuncKind::Wasm { instance: instance_index, code: i }, ty: module.types[t as usize].clone() });
            funcs.push(addr);
        }
        for table in &module.tables {
            tables.push(self.tables.len());
            self.tables.push(TableInst { elem: table.elem, elements: vec![Val::Ref(None); table.limits.min as usize], max: table.limits.max });
        }
        for limits in &module.memories {
            memories.push(self.new_memory(heap, *limits));
        }
        for global in &module.globals {
            let value = const_value(self, &funcs, &globals, &global.init);
            let addr = self.globals.len();
            self.globals.push(GlobalInst { ty: global.ty.ty, mutable: global.ty.mutable, value });
            globals.push(addr);
        }

        let mut elems = Vec::new();
        for elem in &module.elems {
            let items: Vec<Val> = elem.items.iter().map(|op| const_value(self, &funcs, &globals, op)).collect();
            elems.push(self.elems.len());
            self.elems.push(Some(items));
        }
        let mut datas = Vec::new();
        for data in &module.datas {
            datas.push(self.datas.len());
            self.datas.push(Some(data.bytes.clone()));
        }

        let mut exports = Vec::new();
        for export in &module.exports {
            let index = export.index as usize;
            let missing = || InstantiateError::Link("unknown export index".into());
            let ext = match export.kind {
                ExportKind::Func => ExternVal::Func(*funcs.get(index).ok_or_else(missing)?),
                ExportKind::Table => ExternVal::Table(*tables.get(index).ok_or_else(missing)?),
                ExportKind::Memory => ExternVal::Memory(*memories.get(index).ok_or_else(missing)?),
                ExportKind::Global => ExternVal::Global(*globals.get(index).ok_or_else(missing)?),
            };
            exports.push((export.name.clone(), ext));
        }

        self.instances.push(Instance {
            module: module.clone(),
            code: compiled,
            funcs: funcs.clone(),
            tables: tables.clone(),
            memories: memories.clone(),
            globals: globals.clone(),
            elems: elems.clone(),
            datas: datas.clone(),
            exports,
        });

        // Active segments, in order: element then data; each may trap.
        for (i, elem) in module.elems.iter().enumerate() {
            if let ElemMode::Active { table, offset } = &elem.mode {
                let at = const_value(self, &funcs, &globals, offset).as_i32() as u32 as usize;
                let items = self.elems[elems[i]].clone().unwrap_or_default();
                let t = &mut self.tables[tables[*table as usize]];
                if at.checked_add(items.len()).is_none_or(|end| end > t.elements.len()) {
                    return Err(InstantiateError::Trap(Trap::OutOfBoundsTableAccess));
                }
                t.elements[at..at + items.len()].copy_from_slice(&items);
                self.elems[elems[i]] = None;
            }
        }
        for (i, data) in module.datas.iter().enumerate() {
            if let DataMode::Active { memory, offset } = &data.mode {
                let at = const_value(self, &funcs, &globals, offset).as_i32() as u32 as usize;
                let buffer = memory_bytes(heap, self, memories[*memory as usize]);
                if at.checked_add(data.bytes.len()).is_none_or(|end| end > buffer.len()) {
                    return Err(InstantiateError::Trap(Trap::OutOfBoundsMemoryAccess));
                }
                buffer[at..at + data.bytes.len()].copy_from_slice(&data.bytes);
                self.datas[datas[i]] = None;
            }
        }

        if let Some(start) = module.start {
            let addr = funcs[start as usize];
            let mut exec = Execution::start(self, addr, &[]);
            match exec.run(self, heap) {
                Outcome::Done(_) => {}
                Outcome::Trap(t) => return Err(InstantiateError::Trap(t)),
                Outcome::Host { .. } => return Err(InstantiateError::Link("the start function calls an import".into())),
            }
        }
        Ok(instance_index)
    }

    /// A new memory with `limits.min` zeroed pages.
    pub fn new_memory(&mut self, heap: &mut Heap, limits: Limits) -> usize {
        let buffer = heap.alloc_array_buffer(vec![0; limits.min as usize * PAGE_SIZE]);
        self.memories.push(MemInst { buffer, max: limits.max });
        self.memories.len() - 1
    }

    /// The export `name` of an instance.
    pub fn export(&self, instance: usize, name: &str) -> Option<ExternVal> {
        self.instances[instance].exports.iter().find(|(n, _)| n == name).map(|(_, e)| *e)
    }

    /// Starts a call of function `addr` and returns its handle.
    pub fn start_call(&mut self, addr: usize, args: &[Val]) -> usize {
        let exec = Execution::start(self, addr, args);
        self.executions.push(Some(exec));
        self.executions.len() - 1
    }

    /// Creates a host function with the given signature; `host` is the
    /// host's own id for it.
    pub fn add_host_function(&mut self, host: u32, ty: FuncType) -> usize {
        self.funcs.push(FuncInst { kind: FuncKind::Host(host), ty });
        self.funcs.len() - 1
    }

    /// A memory's current buffer (a heap ArrayBuffer object id).
    pub fn memory_buffer(&self, memory: usize) -> usize {
        self.memories[memory].buffer
    }

    /// Grows a memory by `delta` pages, returning the old page count or -1.
    /// The old buffer is detached and a new one takes its bytes.
    pub fn grow_memory(&mut self, heap: &mut Heap, memory: usize, delta: u32) -> i32 {
        let old_buffer = self.memories[memory].buffer;
        let old_pages = (heap.array_buffer_data(old_buffer).map_or(0, |data| data.byte_len()) / PAGE_SIZE) as u32;
        let max = self.memories[memory].max.unwrap_or(MAX_PAGES).min(MAX_PAGES);
        match old_pages.checked_add(delta) {
            Some(new_pages) if new_pages <= max => {
                let mut bytes = std::mem::take(heap.array_buffer_bytes_mut(old_buffer).expect("buffer"));
                bytes.resize(new_pages as usize * PAGE_SIZE, 0);
                heap.detach_array_buffer(old_buffer);
                let buffer = heap.alloc_array_buffer(bytes);
                self.memories[memory].buffer = buffer;
                old_pages as i32
            }
            _ => -1,
        }
    }
}

/// What a run returned.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The function returned these values.
    Done(Vec<Val>),
    /// The run trapped.
    Trap(Trap),
    /// The run called host function `host`; resume with its results.
    Host { host: u32, args: Vec<Val> },
}

#[derive(Clone)]
struct Frame {
    instance: usize,
    code: Rc<Compiled>,
    pc: usize,
    /// Stack index of the first local (the parameters).
    locals_base: usize,
    /// Stack index of the first operand of this frame.
    op_base: usize,
}

/// A running call: its operand stack and frames, which survive host calls.
#[derive(Clone)]
pub struct Execution {
    stack: Vec<Val>,
    frames: Vec<Frame>,
    /// The number of results the outermost call returns.
    results: usize,
    /// A host function called directly, not yet answered.
    pending: Option<u32>,
}

impl Execution {
    /// A call of function `addr` with `args`, ready to run.
    pub fn start(store: &Store, addr: usize, args: &[Val]) -> Execution {
        let mut exec = Execution { stack: args.to_vec(), frames: Vec::new(), results: store.funcs[addr].ty.results.len(), pending: None };
        if let Some((host, args)) = exec.enter(store, addr) {
            // A host function called directly: the run reports it to the host.
            exec.stack = args;
            exec.pending = Some(host);
        }
        exec
    }

    /// Enters function `addr` whose arguments are on top of the stack. A
    /// host function is returned to the caller with its arguments instead.
    fn enter(&mut self, store: &Store, addr: usize) -> Option<(u32, Vec<Val>)> {
        let func = &store.funcs[addr];
        match func.kind {
            FuncKind::Host(id) => {
                let n = func.ty.params.len();
                let args = self.stack.split_off(self.stack.len() - n);
                Some((id, args))
            }
            FuncKind::Wasm { instance, code } => {
                let compiled = store.instances[instance].code[code].clone();
                let locals_base = self.stack.len() - compiled.params.len();
                for &ty in &compiled.locals {
                    self.stack.push(Val::zero(ty));
                }
                let op_base = self.stack.len();
                self.frames.push(Frame { instance, code: compiled, pc: 0, locals_base, op_base });
                None
            }
        }
    }

    /// Answers a host call with its results and continues.
    pub fn resume(&mut self, results: Vec<Val>) {
        self.stack.extend(results);
    }

    /// Runs until the call returns, traps, or needs the host.
    pub fn run(&mut self, store: &mut Store, heap: &mut Heap) -> Outcome {
        if let Some(host) = self.pending.take() {
            return Outcome::Host { host, args: std::mem::take(&mut self.stack) };
        }
        if self.frames.is_empty() {
            // Only a host function was called: its results are the stack.
            let n = self.results;
            return Outcome::Done(self.stack.split_off(self.stack.len() - n));
        }
        match self.step(store, heap) {
            Ok(outcome) => outcome,
            Err(trap) => Outcome::Trap(trap),
        }
    }

    fn step(&mut self, store: &mut Store, heap: &mut Heap) -> Result<Outcome, Trap> {
        loop {
            let Some(frame) = self.frames.last_mut() else {
                let n = self.results;
                return Ok(Outcome::Done(self.stack.split_off(self.stack.len() - n)));
            };
            let op = frame.code.ops[frame.pc];
            frame.pc += 1;
            match op {
                Op::Unreachable => return Err(Trap::Unreachable),
                Op::Br { target, keep, height } => self.branch(target, keep, height),
                Op::BrIf { target, keep, height } => {
                    if self.pop_i32() != 0 {
                        self.branch(target, keep, height);
                    }
                }
                Op::BrUnless { target } => {
                    if self.pop_i32() == 0 {
                        self.frames.last_mut().expect("frame").pc = target as usize;
                    }
                }
                Op::Jump { target } => self.frames.last_mut().expect("frame").pc = target as usize,
                Op::BrTable { table } => {
                    let index = self.pop_i32() as u32 as usize;
                    let code = self.frames.last().expect("frame").code.clone();
                    let entries = &code.br_tables[table as usize];
                    let (target, keep, height) = entries[index.min(entries.len() - 1)];
                    self.branch(target, keep, height);
                }
                Op::Return => {
                    let frame = self.frames.pop().expect("frame");
                    let n = frame.code.results.len();
                    let results = self.stack.split_off(self.stack.len() - n);
                    self.stack.truncate(frame.locals_base);
                    self.stack.extend(results);
                }
                Op::Call { func } => {
                    let addr = store.instances[self.instance()].funcs[func as usize];
                    if let Some(outcome) = self.call(store, addr)? {
                        return Ok(outcome);
                    }
                }
                Op::CallIndirect { type_index, table } => {
                    let index = self.pop_i32() as u32 as usize;
                    let instance = self.instance();
                    let table_addr = store.instances[instance].tables[table as usize];
                    let entry = *store.tables[table_addr].elements.get(index).ok_or(Trap::UndefinedElement)?;
                    let Val::Ref(Some(addr)) = entry else {
                        return Err(Trap::UninitializedElement);
                    };
                    let expected = &store.instances[instance].module.types[type_index as usize];
                    if store.funcs[addr as usize].ty != *expected {
                        return Err(Trap::IndirectCallTypeMismatch);
                    }
                    if let Some(outcome) = self.call(store, addr as usize)? {
                        return Ok(outcome);
                    }
                }
                Op::Drop => {
                    self.stack.pop();
                }
                Op::Select => {
                    let c = self.pop_i32();
                    let b = self.stack.pop().expect("operand");
                    let a = self.stack.pop().expect("operand");
                    self.stack.push(if c != 0 { a } else { b });
                }
                Op::LocalGet(i) => {
                    let base = self.frames.last().expect("frame").locals_base;
                    let v = self.stack[base + i as usize];
                    self.stack.push(v);
                }
                Op::LocalSet(i) => {
                    let base = self.frames.last().expect("frame").locals_base;
                    let v = self.stack.pop().expect("operand");
                    self.stack[base + i as usize] = v;
                }
                Op::LocalTee(i) => {
                    let base = self.frames.last().expect("frame").locals_base;
                    let v = *self.stack.last().expect("operand");
                    self.stack[base + i as usize] = v;
                }
                Op::GlobalGet(i) => {
                    let addr = store.instances[self.instance()].globals[i as usize];
                    self.stack.push(store.globals[addr].value);
                }
                Op::GlobalSet(i) => {
                    let addr = store.instances[self.instance()].globals[i as usize];
                    store.globals[addr].value = self.stack.pop().expect("operand");
                }
                Op::TableGet(t) => {
                    let index = self.pop_i32() as u32 as usize;
                    let addr = store.instances[self.instance()].tables[t as usize];
                    let v = *store.tables[addr].elements.get(index).ok_or(Trap::OutOfBoundsTableAccess)?;
                    self.stack.push(v);
                }
                Op::TableSet(t) => {
                    let v = self.stack.pop().expect("operand");
                    let index = self.pop_i32() as u32 as usize;
                    let addr = store.instances[self.instance()].tables[t as usize];
                    let slot = store.tables[addr].elements.get_mut(index).ok_or(Trap::OutOfBoundsTableAccess)?;
                    *slot = v;
                }
                Op::Load { opcode, offset } => {
                    let ea = self.pop_i32() as u32 as u64 + offset as u64;
                    let memory = self.memory(store);
                    let v = load(memory_bytes(heap, store, memory), ea, opcode)?;
                    self.stack.push(v);
                }
                Op::Store { opcode, offset } => {
                    let v = self.stack.pop().expect("operand");
                    let ea = self.pop_i32() as u32 as u64 + offset as u64;
                    let memory = self.memory(store);
                    store_value(memory_bytes(heap, store, memory), ea, opcode, v)?;
                }
                Op::MemorySize => {
                    let memory = self.memory(store);
                    let pages = memory_bytes(heap, store, memory).len() / PAGE_SIZE;
                    self.stack.push(Val::I32(pages as i32));
                }
                Op::MemoryGrow => {
                    let delta = self.pop_i32() as u32;
                    let memory = self.memory(store);
                    let result = store.grow_memory(heap, memory, delta);
                    self.stack.push(Val::I32(result));
                }
                Op::I32Const(v) => self.stack.push(Val::I32(v)),
                Op::I64Const(v) => self.stack.push(Val::I64(v)),
                Op::F32Const(v) => self.stack.push(Val::F32(v)),
                Op::F64Const(v) => self.stack.push(Val::F64(v)),
                Op::RefNull => self.stack.push(Val::Ref(None)),
                Op::RefIsNull => {
                    let v = self.stack.pop().expect("operand");
                    self.stack.push(Val::I32((v == Val::Ref(None)) as i32));
                }
                Op::RefFunc(f) => {
                    let addr = store.instances[self.instance()].funcs[f as usize];
                    self.stack.push(Val::Ref(Some(addr as u32)));
                }
                Op::Numeric(opcode) => {
                    let arity = numeric_arity(opcode);
                    let args = self.stack.split_off(self.stack.len() - arity);
                    if let Some(v) = numeric(opcode, &args)? {
                        self.stack.push(v);
                    }
                }
                Op::Misc(sub) => {
                    let arg = self.stack.pop().expect("operand");
                    self.stack.push(trunc_saturating(sub, arg));
                }
                _ => self.bulk(store, heap, op)?,
            }
        }
    }

    fn instance(&self) -> usize {
        self.frames.last().expect("frame").instance
    }

    fn pop_i32(&mut self) -> i32 {
        self.stack.pop().expect("operand").as_i32()
    }

    /// The memory address of the current instance's memory 0.
    fn memory(&self, store: &Store) -> usize {
        store.instances[self.instance()].memories[0]
    }

    fn branch(&mut self, target: u32, keep: u32, height: u32) {
        let frame = self.frames.last_mut().expect("frame");
        let keep = keep as usize;
        let from = self.stack.len() - keep;
        let to = frame.op_base + height as usize;
        if to != from {
            for i in 0..keep {
                self.stack[to + i] = self.stack[from + i];
            }
        }
        self.stack.truncate(to + keep);
        frame.pc = target as usize;
    }

    /// Calls function `addr`: a Wasm function is entered (`None`), a host
    /// function stops the run and is returned to the host.
    fn call(&mut self, store: &Store, addr: usize) -> Result<Option<Outcome>, Trap> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(Trap::CallStackExhausted);
        }
        Ok(self.enter(store, addr).map(|(host, args)| Outcome::Host { host, args }))
    }

    fn bulk(&mut self, store: &mut Store, heap: &mut Heap, op: Op) -> Result<(), Trap> {
        let instance = self.instance();
        match op {
            Op::MemoryInit { data } => {
                let n = self.pop_i32() as u32 as usize;
                let src = self.pop_i32() as u32 as usize;
                let dst = self.pop_i32() as u32 as usize;
                let seg = store.instances[instance].datas[data as usize];
                let bytes = store.datas[seg].clone().unwrap_or_default();
                let memory = self.memory(store);
                let mem = memory_bytes(heap, store, memory);
                if src.checked_add(n).is_none_or(|e| e > bytes.len()) || dst.checked_add(n).is_none_or(|e| e > mem.len()) {
                    return Err(Trap::OutOfBoundsMemoryAccess);
                }
                mem[dst..dst + n].copy_from_slice(&bytes[src..src + n]);
            }
            Op::DataDrop(data) => {
                let seg = store.instances[instance].datas[data as usize];
                store.datas[seg] = None;
            }
            Op::MemoryCopy => {
                let n = self.pop_i32() as u32 as usize;
                let src = self.pop_i32() as u32 as usize;
                let dst = self.pop_i32() as u32 as usize;
                let memory = self.memory(store);
                let mem = memory_bytes(heap, store, memory);
                if src.checked_add(n).is_none_or(|e| e > mem.len()) || dst.checked_add(n).is_none_or(|e| e > mem.len()) {
                    return Err(Trap::OutOfBoundsMemoryAccess);
                }
                mem.copy_within(src..src + n, dst);
            }
            Op::MemoryFill => {
                let n = self.pop_i32() as u32 as usize;
                let value = self.pop_i32() as u8;
                let dst = self.pop_i32() as u32 as usize;
                let memory = self.memory(store);
                let mem = memory_bytes(heap, store, memory);
                if dst.checked_add(n).is_none_or(|e| e > mem.len()) {
                    return Err(Trap::OutOfBoundsMemoryAccess);
                }
                mem[dst..dst + n].fill(value);
            }
            Op::TableInit { elem, table } => {
                let n = self.pop_i32() as u32 as usize;
                let src = self.pop_i32() as u32 as usize;
                let dst = self.pop_i32() as u32 as usize;
                let seg = store.instances[instance].elems[elem as usize];
                let items = store.elems[seg].clone().unwrap_or_default();
                let t = &mut store.tables[store.instances[instance].tables[table as usize]].elements;
                if src.checked_add(n).is_none_or(|e| e > items.len()) || dst.checked_add(n).is_none_or(|e| e > t.len()) {
                    return Err(Trap::OutOfBoundsTableAccess);
                }
                t[dst..dst + n].copy_from_slice(&items[src..src + n]);
            }
            Op::ElemDrop(elem) => {
                let seg = store.instances[instance].elems[elem as usize];
                store.elems[seg] = None;
            }
            Op::TableCopy { dst, src } => {
                let n = self.pop_i32() as u32 as usize;
                let s = self.pop_i32() as u32 as usize;
                let d = self.pop_i32() as u32 as usize;
                let src_addr = store.instances[instance].tables[src as usize];
                let dst_addr = store.instances[instance].tables[dst as usize];
                let items: Vec<Val> = store.tables[src_addr].elements.get(s..s + n).ok_or(Trap::OutOfBoundsTableAccess)?.to_vec();
                let t = &mut store.tables[dst_addr].elements;
                if d.checked_add(n).is_none_or(|e| e > t.len()) {
                    return Err(Trap::OutOfBoundsTableAccess);
                }
                t[d..d + n].copy_from_slice(&items);
            }
            Op::TableGrow(table) => {
                let n = self.pop_i32() as u32;
                let init = self.stack.pop().expect("operand");
                let addr = store.instances[instance].tables[table as usize];
                let t = &mut store.tables[addr];
                let old = t.elements.len() as u32;
                let max = t.max.unwrap_or(u32::MAX);
                let result = if old.checked_add(n).is_some_and(|total| total <= max) {
                    t.elements.resize((old + n) as usize, init);
                    old as i32
                } else {
                    -1
                };
                self.stack.push(Val::I32(result));
            }
            Op::TableSize(table) => {
                let addr = store.instances[instance].tables[table as usize];
                self.stack.push(Val::I32(store.tables[addr].elements.len() as i32));
            }
            Op::TableFill(table) => {
                let n = self.pop_i32() as u32 as usize;
                let v = self.stack.pop().expect("operand");
                let d = self.pop_i32() as u32 as usize;
                let addr = store.instances[instance].tables[table as usize];
                let t = &mut store.tables[addr].elements;
                if d.checked_add(n).is_none_or(|e| e > t.len()) {
                    return Err(Trap::OutOfBoundsTableAccess);
                }
                t[d..d + n].fill(v);
            }
            other => unreachable!("bulk called with {other:?}"),
        }
        Ok(())
    }
}

/// How many operands a numeric opcode consumes.
fn numeric_arity(op: u8) -> usize {
    match op {
        0x45 | 0x50 | 0x67..=0x69 | 0x79..=0x7b | 0x8b..=0x91 | 0x99..=0x9f | 0xa7..=0xc4 => 1,
        _ => 2,
    }
}

/// Width in bytes and sign-extension of a load opcode.
fn load_shape(opcode: u8) -> (usize, bool) {
    match opcode {
        0x28 | 0x2a | 0x35 => (4, false),
        0x34 => (4, true),
        0x29 | 0x2b => (8, false),
        0x2c | 0x30 => (1, true),
        0x2d | 0x31 => (1, false),
        0x2e | 0x32 => (2, true),
        _ => (2, false), // 0x2f, 0x33
    }
}

fn load(bytes: &[u8], ea: u64, opcode: u8) -> Result<Val, Trap> {
    let (width, signed) = load_shape(opcode);
    let end = ea.checked_add(width as u64).ok_or(Trap::OutOfBoundsMemoryAccess)?;
    if end > bytes.len() as u64 {
        return Err(Trap::OutOfBoundsMemoryAccess);
    }
    let mut raw = [0u8; 8];
    raw[..width].copy_from_slice(&bytes[ea as usize..end as usize]);
    let unsigned = u64::from_le_bytes(raw);
    let is_i64 = matches!(opcode, 0x29 | 0x30..=0x35);
    Ok(match opcode {
        0x2a => Val::F32(unsigned as u32),
        0x2b => Val::F64(unsigned),
        _ if signed => {
            let shift = 64 - 8 * width as u32;
            let ext = ((unsigned << shift) as i64) >> shift;
            if is_i64 { Val::I64(ext) } else { Val::I32(ext as i32) }
        }
        _ if is_i64 => Val::I64(unsigned as i64),
        _ => Val::I32(unsigned as u32 as i32),
    })
}

fn store_value(bytes: &mut [u8], ea: u64, opcode: u8, v: Val) -> Result<(), Trap> {
    let width = match opcode {
        0x36 | 0x38 | 0x3e => 4,
        0x37 | 0x39 => 8,
        0x3a | 0x3c => 1,
        _ => 2,
    };
    let end = ea.checked_add(width as u64).ok_or(Trap::OutOfBoundsMemoryAccess)?;
    if end > bytes.len() as u64 {
        return Err(Trap::OutOfBoundsMemoryAccess);
    }
    let raw: u64 = match v {
        Val::I32(x) => x as u32 as u64,
        Val::I64(x) => x as u64,
        Val::F32(x) => x as u64,
        Val::F64(x) => x,
        Val::Ref(_) => 0,
    };
    bytes[ea as usize..end as usize].copy_from_slice(&raw.to_le_bytes()[..width]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leb(mut n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let b = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                out.push(b);
                return out;
            }
            out.push(b | 0x80);
        }
    }

    fn section(id: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![id];
        v.extend(leb(body.len()));
        v.extend(body);
        v
    }

    fn vector(items: &[Vec<u8>]) -> Vec<u8> {
        let mut v = leb(items.len());
        for item in items {
            v.extend(item);
        }
        v
    }

    fn name(s: &str) -> Vec<u8> {
        let mut v = leb(s.len());
        v.extend(s.as_bytes());
        v
    }

    fn body(bytes: &[u8]) -> Vec<u8> {
        let mut v = leb(bytes.len());
        v.extend(bytes);
        v
    }

    fn module(sections: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        for s in sections {
            bytes.extend(s);
        }
        bytes
    }

    /// `(i32, i32) -> i32`
    fn sig2_1() -> Vec<u8> {
        vec![0x60, 2, 0x7f, 0x7f, 1, 0x7f]
    }

    /// `(i32) -> i32`
    fn sig1_1() -> Vec<u8> {
        vec![0x60, 1, 0x7f, 1, 0x7f]
    }

    fn export_func(export_name: &str, index: usize) -> Vec<u8> {
        let mut v = name(export_name);
        v.push(0x00);
        v.extend(leb(index));
        v
    }

    fn instantiate(bytes: &[u8]) -> (Store, Heap, usize) {
        let mut store = Store::default();
        let mut heap = Heap::new();
        let m = store.compile(bytes).expect("compile");
        let instance = store.instantiate(&mut heap, m, &[]).expect("instantiate");
        (store, heap, instance)
    }

    fn call(store: &mut Store, heap: &mut Heap, instance: usize, export_name: &str, args: &[Val]) -> Outcome {
        let ExternVal::Func(addr) = store.export(instance, export_name).expect("export") else {
            panic!("not a function");
        };
        let mut exec = Execution::start(store, addr, args);
        exec.run(store, heap)
    }

    #[test]
    fn adds_two_numbers() {
        let bytes = module(&[
            section(1, &vector(&[sig2_1()])),
            section(3, &vector(&[leb(0)])),
            section(7, &vector(&[export_func("add", 0)])),
            section(10, &vector(&[body(&[0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b])])),
        ]);
        let (mut store, mut heap, instance) = instantiate(&bytes);
        assert_eq!(call(&mut store, &mut heap, instance, "add", &[Val::I32(2), Val::I32(3)]), Outcome::Done(vec![Val::I32(5)]));
        assert_eq!(call(&mut store, &mut heap, instance, "add", &[Val::I32(i32::MAX), Val::I32(1)]), Outcome::Done(vec![Val::I32(i32::MIN)]));
    }

    #[test]
    fn loop_and_block_branches_sum_a_range() {
        let code = [
            0x01, 0x01, 0x7f, // one i32 local
            0x02, 0x40, // block
            0x03, 0x40, // loop
            0x20, 0x00, 0x45, 0x0d, 0x01, // if n == 0: br 1 (leave the block)
            0x20, 0x01, 0x20, 0x00, 0x6a, 0x21, 0x01, // acc += n
            0x20, 0x00, 0x41, 0x01, 0x6b, 0x21, 0x00, // n -= 1
            0x0c, 0x00, // br 0 (loop again)
            0x0b, // end loop
            0x0b, // end block
            0x20, 0x01, // acc
            0x0b, // end function
        ];
        let bytes = module(&[
            section(1, &vector(&[sig1_1()])),
            section(3, &vector(&[leb(0)])),
            section(7, &vector(&[export_func("sum", 0)])),
            section(10, &vector(&[body(&code)])),
        ]);
        let (mut store, mut heap, instance) = instantiate(&bytes);
        assert_eq!(call(&mut store, &mut heap, instance, "sum", &[Val::I32(10)]), Outcome::Done(vec![Val::I32(55)]));
        assert_eq!(call(&mut store, &mut heap, instance, "sum", &[Val::I32(0)]), Outcome::Done(vec![Val::I32(0)]));
    }

    #[test]
    fn memory_is_an_array_buffer_shared_with_script() {
        let store_body = [0x00, 0x20, 0x00, 0x20, 0x01, 0x36, 0x02, 0x00, 0x0b];
        let load_body = [0x00, 0x20, 0x00, 0x28, 0x02, 0x00, 0x0b];
        let bytes = module(&[
            section(1, &vector(&[vec![0x60, 2, 0x7f, 0x7f, 0], sig1_1()])),
            section(3, &vector(&[leb(0), leb(1)])),
            section(5, &vector(&[vec![0x00, 0x01]])),
            section(7, &vector(&[export_func("store", 0), export_func("load", 1), vec![3, b'm', b'e', b'm', 0x02, 0x00]])),
            section(10, &vector(&[body(&store_body), body(&load_body)])),
        ]);
        let (mut store, mut heap, instance) = instantiate(&bytes);
        call(&mut store, &mut heap, instance, "store", &[Val::I32(8), Val::I32(0x1234_5678)]);
        assert_eq!(call(&mut store, &mut heap, instance, "load", &[Val::I32(8)]), Outcome::Done(vec![Val::I32(0x1234_5678)]));
        // The bytes the wasm code wrote are the memory's ArrayBuffer.
        let ExternVal::Memory(mem) = store.export(instance, "mem").unwrap_or(ExternVal::Memory(0)) else { panic!() };
        let buffer = store.memory_buffer(mem);
        assert_eq!(&heap.array_buffer_bytes(buffer).expect("buffer")[8..12], &0x1234_5678u32.to_le_bytes());
        assert_eq!(call(&mut store, &mut heap, instance, "load", &[Val::I32(65533)]), Outcome::Trap(Trap::OutOfBoundsMemoryAccess));
    }

    #[test]
    fn grow_detaches_the_old_buffer_and_moves_the_bytes() {
        // memory 1 page; grow(n) returns the old page count
        let grow_body = [0x00, 0x20, 0x00, 0x40, 0x00, 0x0b];
        let bytes = module(&[
            section(1, &vector(&[sig1_1()])),
            section(3, &vector(&[leb(0)])),
            section(5, &vector(&[vec![0x00, 0x01]])),
            section(7, &vector(&[export_func("grow", 0), vec![3, b'm', b'e', b'm', 0x02, 0x00]])),
            section(10, &vector(&[body(&grow_body)])),
        ]);
        let (mut store, mut heap, instance) = instantiate(&bytes);
        let ExternVal::Memory(mem) = store.export(instance, "mem").unwrap_or(ExternVal::Memory(0)) else { panic!() };
        let old = store.memory_buffer(mem);
        assert_eq!(call(&mut store, &mut heap, instance, "grow", &[Val::I32(2)]), Outcome::Done(vec![Val::I32(1)]));
        assert!(heap.array_buffer_bytes(old).map_or(true, |b| b.is_empty()), "old buffer detached");
        assert_eq!(heap.array_buffer_bytes(store.memory_buffer(mem)).map(|bytes| bytes.len()), Some(3 * PAGE_SIZE));
    }

    #[test]
    fn imported_host_call_suspends_and_resumes() {
        // import env.double: (i32) -> i32; f(x) = double(x) * 2
        let import = {
            let mut v = name("env");
            v.extend(name("double"));
            v.push(0x00);
            v.extend(leb(0));
            v
        };
        let f_body = [0x00, 0x20, 0x00, 0x10, 0x00, 0x41, 0x02, 0x6c, 0x0b];
        let bytes = module(&[
            section(1, &vector(&[sig1_1()])),
            section(2, &vector(&[import])),
            section(3, &vector(&[leb(0)])),
            section(7, &vector(&[export_func("f", 1)])),
            section(10, &vector(&[body(&f_body)])),
        ]);
        let mut store = Store::default();
        let mut heap = Heap::new();
        let host = store.add_host_function(7, FuncType { params: vec![ValType::I32], results: vec![ValType::I32] });
        let m = store.compile(&bytes).expect("compile");
        let instance = store.instantiate(&mut heap, m, &[ExternVal::Func(host)]).expect("instantiate");
        let ExternVal::Func(addr) = store.export(instance, "f").expect("export") else { panic!("not a function") };
        let mut exec = Execution::start(&store, addr, &[Val::I32(5)]);
        assert_eq!(exec.run(&mut store, &mut heap), Outcome::Host { host: 7, args: vec![Val::I32(5)] });
        exec.resume(vec![Val::I32(10)]);
        assert_eq!(exec.run(&mut store, &mut heap), Outcome::Done(vec![Val::I32(20)]));
    }

    #[test]
    fn traps_for_unreachable_and_division_by_zero() {
        let bytes = module(&[
            section(1, &vector(&[sig2_1()])),
            section(3, &vector(&[leb(0), leb(0)])),
            section(7, &vector(&[export_func("boom", 0), export_func("div", 1)])),
            section(10, &vector(&[body(&[0x00, 0x00, 0x0b]), body(&[0x00, 0x20, 0x00, 0x20, 0x01, 0x6d, 0x0b])])),
        ]);
        let (mut store, mut heap, instance) = instantiate(&bytes);
        assert_eq!(call(&mut store, &mut heap, instance, "boom", &[Val::I32(0), Val::I32(0)]), Outcome::Trap(Trap::Unreachable));
        assert_eq!(call(&mut store, &mut heap, instance, "div", &[Val::I32(7), Val::I32(0)]), Outcome::Trap(Trap::IntegerDivideByZero));
        assert_eq!(call(&mut store, &mut heap, instance, "div", &[Val::I32(7), Val::I32(2)]), Outcome::Done(vec![Val::I32(3)]));
    }

    #[test]
    fn numeric_operators_follow_the_spec_edges() {
        use crate::wasm::numeric::numeric;
        assert_eq!(numeric(0x6d, &[Val::I32(i32::MIN), Val::I32(-1)]), Err(Trap::IntegerOverflow));
        assert_eq!(numeric(0x96, &[Val::F32(f32::NAN.to_bits()), Val::F32(1.0f32.to_bits())]).unwrap(), Some(Val::F32(f32::NAN.to_bits())));
        assert_eq!(numeric(0x90, &[Val::F32(2.5f32.to_bits())]).unwrap(), Some(Val::F32(2.0f32.to_bits())));
        assert_eq!(numeric(0xa8, &[Val::F32(f32::NAN.to_bits())]), Err(Trap::InvalidConversionToInteger));
        assert_eq!(numeric(0x74, &[Val::I32(1), Val::I32(33)]).unwrap(), Some(Val::I32(2)));
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "wasm::Store {{ instances: {}, funcs: {} }}", self.instances.len(), self.funcs.len())
    }
}
