//! Validation and lowering of function bodies.
//!
//! Each body is type-checked against the WebAssembly rules and lowered to a
//! compact [`Op`] list with branch targets and stack heights resolved, so the
//! interpreter never decodes or searches for block boundaries at run time.

use super::decode::{FuncType, ImportDesc, Module, ValType};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub message: String,
    pub offset: usize,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at byte {})", self.message, self.offset)
    }
}

type Result<T> = std::result::Result<T, ValidationError>;

/// One lowered instruction. Immediates are resolved; `Numeric` carries the
/// original opcode, since numeric operators share one executor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Unreachable,
    /// Branch: keep the top `keep` values, drop the stack to `height`.
    Br { target: u32, keep: u32, height: u32 },
    BrIf { target: u32, keep: u32, height: u32 },
    /// Jump to `target` when the condition is zero (the `if` skip).
    BrUnless { target: u32 },
    /// Plain jump, where the stack already has the right shape.
    Jump { target: u32 },
    /// `br_table`: an index into the function's branch tables.
    BrTable { table: u32 },
    Return,
    Call { func: u32 },
    CallIndirect { type_index: u32, table: u32 },
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    TableGet(u32),
    TableSet(u32),
    Load { opcode: u8, offset: u32 },
    Store { opcode: u8, offset: u32 },
    MemorySize,
    MemoryGrow,
    I32Const(i32),
    I64Const(i64),
    F32Const(u32),
    F64Const(u64),
    RefNull,
    RefIsNull,
    RefFunc(u32),
    /// A numeric or conversion operator, by its opcode.
    Numeric(u8),
    /// A `0xfc`-prefixed operator (saturating truncation, bulk memory and table).
    Misc(u32),
    MemoryInit { data: u32 },
    DataDrop(u32),
    MemoryCopy,
    MemoryFill,
    TableInit { elem: u32, table: u32 },
    ElemDrop(u32),
    TableCopy { dst: u32, src: u32 },
    TableGrow(u32),
    TableSize(u32),
    TableFill(u32),
}

/// A branch target that is not known until its block ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Patch {
    Op(usize),
    /// Entry `entry` of branch table `table`.
    Table(usize, usize),
}

/// A validated, lowered function.
#[derive(Debug, Clone, PartialEq)]
pub struct Compiled {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
    /// Types of the declared locals, after the parameters.
    pub locals: Vec<ValType>,
    pub ops: Vec<Op>,
    /// `br_table` entries: `(target, keep, height)`, the default last.
    pub br_tables: Vec<Vec<(u32, u32, u32)>>,
}

/// What a function body is checked against: the module's index spaces.
pub struct FuncEnv<'a> {
    pub module: &'a Module,
    /// The type index of every function, imports first.
    pub func_types: &'a [u32],
    /// The element type of every table, imports first.
    pub table_types: &'a [ValType],
    pub memory_count: usize,
    /// Type and mutability of every global, imports first.
    pub globals: &'a [(ValType, bool)],
    pub elem_count: usize,
    pub data_count: Option<u32>,
}

/// A stack slot's type; `None` is the polymorphic type after a branch.
type Slot = Option<ValType>;

#[derive(Clone)]
struct Ctrl {
    is_loop: bool,
    is_if: bool,
    seen_else: bool,
    start: Vec<ValType>,
    end: Vec<ValType>,
    /// Stack height at entry (values below it belong to outer frames).
    height: usize,
    unreachable: bool,
    /// Where a backward branch to this loop goes.
    loop_pc: u32,
    /// Forward branches to patch when this block ends.
    patches: Vec<Patch>,
    /// The `if`'s skip jump, patched at `else` or at `end`.
    else_skip: Option<usize>,
}

/// The consumed and produced types of a numeric operator.
fn numeric_sig(op: u8) -> Option<(&'static [ValType], Option<ValType>)> {
    use ValType::*;
    const I32_1: &[ValType] = &[I32];
    const I32_2: &[ValType] = &[I32, I32];
    const I64_1: &[ValType] = &[I64];
    const I64_2: &[ValType] = &[I64, I64];
    const F32_1: &[ValType] = &[F32];
    const F32_2: &[ValType] = &[F32, F32];
    const F64_1: &[ValType] = &[F64];
    const F64_2: &[ValType] = &[F64, F64];
    Some(match op {
        0x45 => (I32_1, Some(I32)),
        0x46..=0x4f => (I32_2, Some(I32)),
        0x50 => (I64_1, Some(I32)),
        0x51..=0x5a => (I64_2, Some(I32)),
        0x5b..=0x60 => (F32_2, Some(I32)),
        0x61..=0x66 => (F64_2, Some(I32)),
        0x67..=0x69 => (I32_1, Some(I32)),
        0x6a..=0x78 => (I32_2, Some(I32)),
        0x79..=0x7b => (I64_1, Some(I64)),
        0x7c..=0x8a => (I64_2, Some(I64)),
        0x8b..=0x91 => (F32_1, Some(F32)),
        0x92..=0x98 => (F32_2, Some(F32)),
        0x99..=0x9f => (F64_1, Some(F64)),
        0xa0..=0xa6 => (F64_2, Some(F64)),
        0xa7 => (I64_1, Some(I32)),
        0xa8 | 0xa9 => (F32_1, Some(I32)),
        0xaa | 0xab => (F64_1, Some(I32)),
        0xac | 0xad => (I32_1, Some(I64)),
        0xae | 0xaf => (F32_1, Some(I64)),
        0xb0 | 0xb1 => (F64_1, Some(I64)),
        0xb2 | 0xb3 => (I32_1, Some(F32)),
        0xb4 | 0xb5 => (I64_1, Some(F32)),
        0xb6 => (F64_1, Some(F32)),
        0xb7 | 0xb8 => (I32_1, Some(F64)),
        0xb9 | 0xba => (I64_1, Some(F64)),
        0xbb => (F32_1, Some(F64)),
        0xbc => (F32_1, Some(I32)),
        0xbd => (F64_1, Some(I64)),
        0xbe => (I32_1, Some(F32)),
        0xbf => (I64_1, Some(F64)),
        0xc0 | 0xc1 => (I32_1, Some(I32)),
        0xc2..=0xc4 => (I64_1, Some(I64)),
        _ => return None,
    })
}

/// The result type of a load opcode (0x28..=0x35).
fn load_type(op: u8) -> ValType {
    match op {
        0x28 | 0x2c | 0x2d | 0x2e | 0x2f => ValType::I32,
        0x29 | 0x30 | 0x31 | 0x32 | 0x33 | 0x34 | 0x35 => ValType::I64,
        0x2a => ValType::F32,
        _ => ValType::F64,
    }
}

/// The stored type of a store opcode (0x36..=0x3e).
fn store_type(op: u8) -> ValType {
    match op {
        0x36 | 0x3a | 0x3b => ValType::I32,
        0x37 | 0x3c | 0x3d | 0x3e => ValType::I64,
        0x38 => ValType::F32,
        _ => ValType::F64,
    }
}

/// The largest allowed alignment hint (log2) for a memory access.
fn max_align(op: u8) -> u32 {
    match op {
        0x28 | 0x2a | 0x34 | 0x35 | 0x36 | 0x38 | 0x3e => 2,
        0x29 | 0x2b | 0x37 | 0x39 => 3,
        0x2e | 0x2f | 0x31 | 0x32 | 0x33 | 0x3b | 0x3d => 1,
        _ => 0,
    }
}

struct Validator<'a> {
    env: &'a FuncEnv<'a>,
    bytes: &'a [u8],
    pos: usize,
    locals: Vec<ValType>,
    func_type: &'a FuncType,
    stack: Vec<Slot>,
    ctrls: Vec<Ctrl>,
    ops: Vec<Op>,
    br_tables: Vec<Vec<(u32, u32, u32)>>,
}

impl<'a> Validator<'a> {
    fn fail<T>(&self, message: impl Into<String>) -> Result<T> {
        Err(ValidationError { message: message.into(), offset: self.pos })
    }

    fn byte(&mut self) -> Result<u8> {
        match self.bytes.get(self.pos) {
            Some(&b) => {
                self.pos += 1;
                Ok(b)
            }
            None => self.fail("unexpected end of function body"),
        }
    }

    fn leb(&mut self, bits: u32, signed: bool) -> Result<i128> {
        let mut result: i128 = 0;
        let mut shift = 0u32;
        let max_bytes = bits.div_ceil(7);
        for i in 0..max_bytes {
            let b = self.byte()?;
            result |= ((b & 0x7f) as i128) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if signed && shift < 128 && (b & 0x40) != 0 {
                    result |= -1i128 << shift;
                }
                let fits = if signed {
                    let min = -(1i128 << (bits - 1));
                    let max = (1i128 << (bits - 1)) - 1;
                    (min..=max).contains(&result)
                } else {
                    result < (1i128 << bits)
                };
                if !fits {
                    return self.fail("integer too large");
                }
                return Ok(result);
            }
            if i + 1 == max_bytes {
                break;
            }
        }
        self.fail("integer representation too long")
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(self.leb(32, false)? as u32)
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(self.leb(32, true)? as i32)
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(self.leb(64, true)? as i64)
    }

    fn fixed<const N: usize>(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for i in 0..N {
            v |= (self.byte()? as u64) << (8 * i);
        }
        Ok(v)
    }

    fn val_type_byte(&mut self) -> Result<ValType> {
        Ok(match self.byte()? {
            0x7f => ValType::I32,
            0x7e => ValType::I64,
            0x7d => ValType::F32,
            0x7c => ValType::F64,
            0x70 => ValType::FuncRef,
            0x6f => ValType::ExternRef,
            _ => return self.fail("invalid value type"),
        })
    }

    fn push_val(&mut self, ty: ValType) {
        self.stack.push(Some(ty));
    }

    fn push_vals(&mut self, types: &[ValType]) {
        for &t in types {
            self.push_val(t);
        }
    }

    /// Pops one slot, checking it holds `expect` when one is given.
    fn pop(&mut self, expect: Option<ValType>) -> Result<Slot> {
        let (height, unreachable) = {
            let ctrl = self.ctrls.last().expect("a frame is open");
            (ctrl.height, ctrl.unreachable)
        };
        if self.stack.len() == height {
            if unreachable {
                return Ok(expect.map(Some).unwrap_or(None));
            }
            return self.fail("type mismatch: not enough operands on the stack");
        }
        let actual = self.stack.pop().expect("above the frame height");
        match (actual, expect) {
            (Some(a), Some(e)) if a != e => self.fail(format!("type mismatch: expected {e:?}, found {a:?}")),
            (a, _) => Ok(a),
        }
    }

    fn pop_val(&mut self, ty: ValType) -> Result<()> {
        self.pop(Some(ty)).map(|_| ())
    }

    fn pop_vals(&mut self, types: &[ValType]) -> Result<()> {
        for &t in types.iter().rev() {
            self.pop_val(t)?;
        }
        Ok(())
    }

    fn set_unreachable(&mut self) {
        let ctrl = self.ctrls.last_mut().expect("a frame is open");
        self.stack.truncate(ctrl.height);
        ctrl.unreachable = true;
    }

    /// The frame index a label depth refers to.
    fn frame_of(&self, depth: u32) -> Result<usize> {
        match self.ctrls.len().checked_sub(1 + depth as usize) {
            Some(i) => Ok(i),
            None => self.fail("unknown label"),
        }
    }

    fn label_types(&self, depth: u32) -> Result<Vec<ValType>> {
        let ctrl = &self.ctrls[self.frame_of(depth)?];
        Ok(if ctrl.is_loop { ctrl.start.clone() } else { ctrl.end.clone() })
    }

    /// The target of a branch to frame `idx`: a known pc for loops, and
    /// `u32::MAX` (patched at the block's end) for forward blocks.
    fn target(&self, idx: usize) -> u32 {
        let ctrl = &self.ctrls[idx];
        if ctrl.is_loop { ctrl.loop_pc } else { u32::MAX }
    }

    /// Records that the branch op at `at` jumps to frame `idx`.
    fn branch(&mut self, idx: usize, at: usize) {
        if !self.ctrls[idx].is_loop {
            self.ctrls[idx].patches.push(Patch::Op(at));
        }
    }

    fn block_type(&mut self) -> Result<(Vec<ValType>, Vec<ValType>)> {
        match self.bytes.get(self.pos).copied() {
            Some(0x40) => {
                self.pos += 1;
                Ok((vec![], vec![]))
            }
            Some(0x7f | 0x7e | 0x7d | 0x7c | 0x70 | 0x6f) => {
                let t = self.val_type_byte()?;
                Ok((vec![], vec![t]))
            }
            Some(_) => {
                let index = self.leb(33, true)? as usize;
                match self.env.module.types.get(index) {
                    Some(ty) => Ok((ty.params.clone(), ty.results.clone())),
                    None => self.fail("unknown type"),
                }
            }
            None => self.fail("unexpected end of function body"),
        }
    }

    fn open(&mut self, is_loop: bool, is_if: bool, start: Vec<ValType>, end: Vec<ValType>) {
        let height = self.stack.len();
        let loop_pc = self.ops.len() as u32;
        self.ctrls.push(Ctrl {
            is_loop,
            is_if,
            seen_else: false,
            start: start.clone(),
            end,
            height,
            unreachable: false,
            loop_pc,
            patches: Vec::new(),
            else_skip: None,
        });
        self.push_vals(&start);
    }

    /// Checks the frame's end types and pops it.
    fn close(&mut self) -> Result<Ctrl> {
        let end = self.ctrls.last().expect("a frame is open").end.clone();
        self.pop_vals(&end)?;
        let height = self.ctrls.last().expect("a frame is open").height;
        if self.stack.len() != height {
            return self.fail("type mismatch: values left on the stack at end of block");
        }
        Ok(self.ctrls.pop().expect("a frame is open"))
    }

    fn patch_all(&mut self, patches: &[Patch], pc: u32) {
        for patch in patches {
            match *patch {
                Patch::Op(i) => match &mut self.ops[i] {
                    Op::Br { target, .. } | Op::BrIf { target, .. } | Op::BrUnless { target } | Op::Jump { target } => *target = pc,
                    _ => unreachable!("only branch ops are patched"),
                },
                Patch::Table(table, entry) => self.br_tables[table][entry].0 = pc,
            }
        }
    }

    fn memarg(&mut self, op: u8) -> Result<u32> {
        if self.env.memory_count == 0 {
            return self.fail("unknown memory 0");
        }
        let align = self.u32()?;
        if align > max_align(op) {
            return self.fail("alignment must not be larger than natural");
        }
        self.u32()
    }

    fn run(&mut self) -> Result<Vec<Op>> {
        let results = self.func_type.results.clone();
        self.open(false, false, vec![], results.clone());
        while !self.ctrls.is_empty() {
            if self.pos >= self.bytes.len() {
                return self.fail("unexpected end of function body");
            }
            let op = self.byte()?;
            self.instruction(op)?;
        }
        if self.pos != self.bytes.len() {
            return self.fail("operators remaining after end of function");
        }
        Ok(std::mem::take(&mut self.ops))
    }

    fn instruction(&mut self, op: u8) -> Result<()> {
        match op {
            0x00 => {
                self.ops.push(Op::Unreachable);
                self.set_unreachable();
            }
            0x01 => {}
            0x02 | 0x03 => {
                let (start, end) = self.block_type()?;
                self.open(op == 0x03, false, start, end);
            }
            0x04 => {
                let (start, end) = self.block_type()?;
                self.pop_val(ValType::I32)?;
                let skip = self.ops.len();
                self.ops.push(Op::BrUnless { target: u32::MAX });
                self.open(false, true, start, end);
                self.ctrls.last_mut().expect("open").else_skip = Some(skip);
            }
            0x05 => {
                let ctrl = self.ctrls.last().expect("open").clone();
                if !ctrl.is_if || ctrl.seen_else {
                    return self.fail("else without if");
                }
                self.pop_vals(&ctrl.end)?;
                if self.stack.len() != ctrl.height {
                    return self.fail("type mismatch: values left before else");
                }
                // The then-branch ends here: jump over the else-branch.
                let jump = self.ops.len();
                self.ops.push(Op::Jump { target: u32::MAX });
                let else_pc = self.ops.len() as u32;
                let frame = self.ctrls.last_mut().expect("open");
                frame.patches.push(Patch::Op(jump));
                frame.seen_else = true;
                frame.unreachable = false;
                if let Some(skip) = frame.else_skip.take() {
                    self.ops[skip] = Op::BrUnless { target: else_pc };
                }
                self.push_vals(&ctrl.start);
            }
            0x0b => {
                let frame = self.ctrls.last().expect("open");
                let (is_if, seen_else) = (frame.is_if, frame.seen_else);
                let is_function = self.ctrls.len() == 1;
                let ctrl = self.close()?;
                if is_if && !seen_else && ctrl.start != ctrl.end {
                    return self.fail("type mismatch: if without else must have matching types");
                }
                let end_pc = self.ops.len() as u32;
                if let Some(skip) = ctrl.else_skip {
                    self.ops[skip] = Op::BrUnless { target: end_pc };
                }
                self.patch_all(&ctrl.patches, end_pc);
                if is_function {
                    self.ops.push(Op::Return);
                } else {
                    self.push_vals(&ctrl.end);
                }
            }
            0x0c => {
                let depth = self.u32()?;
                let idx = self.frame_of(depth)?;
                let types = self.label_types(depth)?;
                self.pop_vals(&types)?;
                let at = self.ops.len();
                self.ops.push(Op::Br { target: self.target(idx), keep: types.len() as u32, height: self.ctrls[idx].height as u32 });
                self.branch(idx, at);
                self.set_unreachable();
            }
            0x0d => {
                let depth = self.u32()?;
                let idx = self.frame_of(depth)?;
                self.pop_val(ValType::I32)?;
                let types = self.label_types(depth)?;
                self.pop_vals(&types)?;
                let at = self.ops.len();
                self.ops.push(Op::BrIf { target: self.target(idx), keep: types.len() as u32, height: self.ctrls[idx].height as u32 });
                self.branch(idx, at);
                self.push_vals(&types);
            }
            0x0e => {
                let count = self.u32()? as usize;
                let mut labels = Vec::with_capacity(count + 1);
                for _ in 0..=count {
                    labels.push(self.u32()?);
                }
                self.pop_val(ValType::I32)?;
                let default = *labels.last().expect("a default label");
                let arity = self.label_types(default)?.len();
                let table = self.br_tables.len();
                let mut entries = Vec::with_capacity(labels.len());
                for (entry, &depth) in labels.iter().enumerate() {
                    let types = self.label_types(depth)?;
                    if types.len() != arity {
                        return self.fail("type mismatch in br_table targets");
                    }
                    let idx = self.frame_of(depth)?;
                    entries.push((self.target(idx), types.len() as u32, self.ctrls[idx].height as u32));
                    if !self.ctrls[idx].is_loop {
                        self.ctrls[idx].patches.push(Patch::Table(table, entry));
                    }
                }
                let default_types = self.label_types(default)?;
                self.pop_vals(&default_types)?;
                self.br_tables.push(entries);
                self.ops.push(Op::BrTable { table: table as u32 });
                self.set_unreachable();
            }
            0x0f => {
                let results = self.func_type.results.clone();
                self.pop_vals(&results)?;
                self.ops.push(Op::Return);
                self.set_unreachable();
            }
            0x10 => {
                let index = self.u32()? as usize;
                let type_index = match self.env.func_types.get(index) {
                    Some(&t) => t as usize,
                    None => return self.fail("unknown function"),
                };
                let ty = &self.env.module.types[type_index];
                self.pop_vals(&ty.params.clone())?;
                self.ops.push(Op::Call { func: index as u32 });
                self.push_vals(&ty.results.clone());
            }
            0x11 => {
                let type_index = self.u32()?;
                let table = self.u32()?;
                if table as usize >= self.env.table_types.len() {
                    return self.fail("unknown table");
                }
                let ty = match self.env.module.types.get(type_index as usize) {
                    Some(ty) => ty.clone(),
                    None => return self.fail("unknown type"),
                };
                self.pop_val(ValType::I32)?;
                self.pop_vals(&ty.params)?;
                self.ops.push(Op::CallIndirect { type_index, table });
                self.push_vals(&ty.results);
            }
            0x1a => {
                self.pop(None)?;
                self.ops.push(Op::Drop);
            }
            0x1b => {
                self.pop_val(ValType::I32)?;
                let a = self.pop(None)?;
                let b = self.pop(a)?;
                let t = a.or(b);
                if matches!(t, Some(ValType::FuncRef | ValType::ExternRef)) {
                    return self.fail("select without a type takes numeric operands");
                }
                self.ops.push(Op::Select);
                self.stack.push(t);
            }
            0x1c => {
                if self.u32()? != 1 {
                    return self.fail("invalid result arity for select");
                }
                let t = self.val_type_byte()?;
                self.pop_val(ValType::I32)?;
                self.pop_val(t)?;
                self.pop_val(t)?;
                self.ops.push(Op::Select);
                self.push_val(t);
            }
            0x20 | 0x21 | 0x22 => {
                let i = self.u32()?;
                let Some(&t) = self.locals.get(i as usize) else {
                    return self.fail("unknown local");
                };
                match op {
                    0x20 => {
                        self.ops.push(Op::LocalGet(i));
                        self.push_val(t);
                    }
                    0x21 => {
                        self.pop_val(t)?;
                        self.ops.push(Op::LocalSet(i));
                    }
                    _ => {
                        self.pop_val(t)?;
                        self.ops.push(Op::LocalTee(i));
                        self.push_val(t);
                    }
                }
            }
            0x23 | 0x24 => {
                let i = self.u32()?;
                let Some(&(t, mutable)) = self.env.globals.get(i as usize) else {
                    return self.fail("unknown global");
                };
                if op == 0x23 {
                    self.ops.push(Op::GlobalGet(i));
                    self.push_val(t);
                } else {
                    if !mutable {
                        return self.fail("global is immutable");
                    }
                    self.pop_val(t)?;
                    self.ops.push(Op::GlobalSet(i));
                }
            }
            0x25 => {
                let t = self.u32()?;
                let elem = self.table_elem(t)?;
                self.pop_val(ValType::I32)?;
                self.ops.push(Op::TableGet(t));
                self.push_val(elem);
            }
            0x26 => {
                let t = self.u32()?;
                let elem = self.table_elem(t)?;
                self.pop_val(elem)?;
                self.pop_val(ValType::I32)?;
                self.ops.push(Op::TableSet(t));
            }
            0x28..=0x35 => {
                let offset = self.memarg(op)?;
                self.pop_val(ValType::I32)?;
                self.ops.push(Op::Load { opcode: op, offset });
                self.push_val(load_type(op));
            }
            0x36..=0x3e => {
                let offset = self.memarg(op)?;
                self.pop_val(store_type(op))?;
                self.pop_val(ValType::I32)?;
                self.ops.push(Op::Store { opcode: op, offset });
            }
            0x3f | 0x40 => {
                if self.env.memory_count == 0 {
                    return self.fail("unknown memory 0");
                }
                if self.byte()? != 0 {
                    return self.fail("zero byte expected");
                }
                if op == 0x40 {
                    self.pop_val(ValType::I32)?;
                    self.ops.push(Op::MemoryGrow);
                } else {
                    self.ops.push(Op::MemorySize);
                }
                self.push_val(ValType::I32);
            }
            0x41 => {
                let v = self.i32()?;
                self.ops.push(Op::I32Const(v));
                self.push_val(ValType::I32);
            }
            0x42 => {
                let v = self.i64()?;
                self.ops.push(Op::I64Const(v));
                self.push_val(ValType::I64);
            }
            0x43 => {
                let v = self.fixed::<4>()? as u32;
                self.ops.push(Op::F32Const(v));
                self.push_val(ValType::F32);
            }
            0x44 => {
                let v = self.fixed::<8>()?;
                self.ops.push(Op::F64Const(v));
                self.push_val(ValType::F64);
            }
            0x45..=0xc4 => {
                let Some((params, result)) = numeric_sig(op) else {
                    return self.fail(format!("unknown opcode 0x{op:02x}"));
                };
                self.pop_vals(params)?;
                self.ops.push(Op::Numeric(op));
                if let Some(r) = result {
                    self.push_val(r);
                }
            }
            0xd0 => {
                let t = self.val_type_byte()?;
                if !matches!(t, ValType::FuncRef | ValType::ExternRef) {
                    return self.fail("invalid reference type");
                }
                self.ops.push(Op::RefNull);
                self.push_val(t);
            }
            0xd1 => {
                let t = self.pop(None)?;
                if matches!(t, Some(ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64)) {
                    return self.fail("reference type expected");
                }
                self.ops.push(Op::RefIsNull);
                self.push_val(ValType::I32);
            }
            0xd2 => {
                let f = self.u32()?;
                if f as usize >= self.env.func_types.len() {
                    return self.fail("unknown function");
                }
                self.ops.push(Op::RefFunc(f));
                self.push_val(ValType::FuncRef);
            }
            0xfc => {
                let sub = self.u32()?;
                self.misc(sub)?;
            }
            _ => return self.fail(format!("unknown opcode 0x{op:02x}")),
        }
        Ok(())
    }

    fn require_data(&self, data: u32) -> Result<()> {
        match self.env.data_count {
            Some(count) if data < count => Ok(()),
            Some(_) => self.fail("unknown data segment"),
            None => self.fail("data count section is required"),
        }
    }

    fn table_elem(&self, table: u32) -> Result<ValType> {
        match self.env.table_types.get(table as usize) {
            Some(&t) => Ok(t),
            None => self.fail("unknown table"),
        }
    }

    fn require_memory(&self) -> Result<()> {
        if self.env.memory_count == 0 {
            return self.fail("unknown memory 0");
        }
        Ok(())
    }

    fn misc(&mut self, sub: u32) -> Result<()> {
        let i32s = [ValType::I32, ValType::I32, ValType::I32];
        match sub {
            0..=7 => {
                let (source, result) = match sub {
                    0 | 1 => (ValType::F32, ValType::I32),
                    2 | 3 => (ValType::F64, ValType::I32),
                    4 | 5 => (ValType::F32, ValType::I64),
                    _ => (ValType::F64, ValType::I64),
                };
                self.pop_val(source)?;
                self.ops.push(Op::Misc(sub));
                self.push_val(result);
            }
            8 => {
                let data = self.u32()?;
                if self.byte()? != 0 {
                    return self.fail("zero byte expected");
                }
                self.require_memory()?;
                self.require_data(data)?;
                self.pop_vals(&i32s)?;
                self.ops.push(Op::MemoryInit { data });
            }
            9 => {
                let data = self.u32()?;
                self.require_data(data)?;
                self.ops.push(Op::DataDrop(data));
            }
            10 => {
                if self.byte()? != 0 || self.byte()? != 0 {
                    return self.fail("zero byte expected");
                }
                self.require_memory()?;
                self.pop_vals(&i32s)?;
                self.ops.push(Op::MemoryCopy);
            }
            11 => {
                if self.byte()? != 0 {
                    return self.fail("zero byte expected");
                }
                self.require_memory()?;
                self.pop_vals(&i32s)?;
                self.ops.push(Op::MemoryFill);
            }
            12 => {
                let elem = self.u32()?;
                let table = self.u32()?;
                if elem as usize >= self.env.elem_count || table as usize >= self.env.table_types.len() {
                    return self.fail("unknown element or table");
                }
                self.pop_vals(&i32s)?;
                self.ops.push(Op::TableInit { elem, table });
            }
            13 => {
                let elem = self.u32()?;
                if elem as usize >= self.env.elem_count {
                    return self.fail("unknown element");
                }
                self.ops.push(Op::ElemDrop(elem));
            }
            14 => {
                let dst = self.u32()?;
                let src = self.u32()?;
                if dst as usize >= self.env.table_types.len() || src as usize >= self.env.table_types.len() {
                    return self.fail("unknown table");
                }
                self.pop_vals(&i32s)?;
                self.ops.push(Op::TableCopy { dst, src });
            }
            15 => {
                let t = self.u32()?;
                let elem = self.table_elem(t)?;
                self.pop_val(ValType::I32)?;
                self.pop_val(elem)?;
                self.ops.push(Op::TableGrow(t));
                self.push_val(ValType::I32);
            }
            16 => {
                let t = self.u32()?;
                self.ops.push(Op::TableSize(t));
                self.push_val(ValType::I32);
            }
            17 => {
                let t = self.u32()?;
                let elem = self.table_elem(t)?;
                self.pop_val(ValType::I32)?;
                self.pop_val(elem)?;
                self.pop_val(ValType::I32)?;
                self.ops.push(Op::TableFill(t));
            }
            _ => return self.fail(format!("unknown operator 0xfc {sub}")),
        }
        Ok(())
    }
}

/// Validates the body of function `func` (an index into `env.func_types`)
/// with its declared `locals`, and lowers it.
pub fn compile_function(env: &FuncEnv<'_>, func: usize, locals: &[ValType], body: &[u8]) -> Result<Compiled> {
    let Some(&type_index) = env.func_types.get(func) else {
        return Err(ValidationError { message: "unknown function".into(), offset: 0 });
    };
    let Some(func_type) = env.module.types.get(type_index as usize) else {
        return Err(ValidationError { message: "unknown type".into(), offset: 0 });
    };
    let mut all_locals = func_type.params.clone();
    all_locals.extend_from_slice(locals);
    let mut validator = Validator {
        env,
        bytes: body,
        pos: 0,
        locals: all_locals,
        func_type,
        stack: Vec::new(),
        ctrls: Vec::new(),
        ops: Vec::new(),
        br_tables: Vec::new(),
    };
    let ops = validator.run()?;
    Ok(Compiled {
        params: func_type.params.clone(),
        results: func_type.results.clone(),
        locals: locals.to_vec(),
        ops,
        br_tables: validator.br_tables,
    })
}

/// The type index of every function in the module's function index space
/// (imports first, then definitions).
pub fn function_type_indices(module: &Module) -> Vec<u32> {
    let mut indices: Vec<u32> = module
        .imports
        .iter()
        .filter_map(|imp| match imp.desc {
            ImportDesc::Func(t) => Some(t),
            _ => None,
        })
        .collect();
    indices.extend_from_slice(&module.funcs);
    indices
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::decode::decode;

    fn module(bytes: &[u8]) -> Module {
        decode(bytes).expect("decode")
    }

    fn compile_all(m: &Module) -> Result<Vec<Compiled>> {
        let func_types = function_type_indices(m);
        let globals: Vec<(ValType, bool)> = m
            .imports
            .iter()
            .filter_map(|i| match i.desc {
                ImportDesc::Global(g) => Some((g.ty, g.mutable)),
                _ => None,
            })
            .chain(m.globals.iter().map(|g| (g.ty.ty, g.ty.mutable)))
            .collect();
        let table_types: Vec<ValType> = m.imports.iter().filter_map(|i| match i.desc { ImportDesc::Table(t) => Some(t.elem), _ => None }).chain(m.tables.iter().map(|t| t.elem)).collect();
        let memory_count = m.memories.len() + m.imports.iter().filter(|i| matches!(i.desc, ImportDesc::Memory(_))).count();
        let env = FuncEnv {
            module: m,
            func_types: &func_types,
            table_types: &table_types,
            memory_count,
            globals: &globals,
            elem_count: m.elems.len(),
            data_count: Some(m.datas.len() as u32),
        };
        let imported = func_types.len() - m.funcs.len();
        m.codes
            .iter()
            .enumerate()
            .map(|(i, code)| compile_function(&env, imported + i, &code.locals, &m.bytes[code.body.clone()]))
            .collect()
    }

    /// `(module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))`
    fn add_bytes() -> Vec<u8> {
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend([0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f]);
        bytes.extend([0x03, 0x02, 0x01, 0x00]);
        bytes.extend([0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00]);
        bytes.extend([0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b]);
        bytes
    }

    #[test]
    fn lowers_the_add_function() {
        let compiled = compile_all(&module(&add_bytes())).expect("valid");
        assert_eq!(compiled[0].params, vec![ValType::I32, ValType::I32]);
        assert_eq!(compiled[0].results, vec![ValType::I32]);
        assert_eq!(
            compiled[0].ops,
            vec![Op::LocalGet(0), Op::LocalGet(1), Op::Numeric(0x6a), Op::Return]
        );
    }

    #[test]
    fn rejects_an_operand_of_the_wrong_type() {
        // i32.add applied to an i64 constant
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend([0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f]);
        bytes.extend([0x03, 0x02, 0x01, 0x00]);
        bytes.extend([0x0a, 0x09, 0x01, 0x07, 0x00, 0x42, 0x01, 0x41, 0x01, 0x6a, 0x0b]);
        let error = compile_all(&module(&bytes)).unwrap_err();
        assert!(error.message.contains("type mismatch"), "{error}");
    }

    #[test]
    fn block_branch_targets_are_resolved() {
        // (func (result i32) block (result i32) i32.const 5 br 0 end)
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend([0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f]);
        bytes.extend([0x03, 0x02, 0x01, 0x00]);
        bytes.extend([0x0a, 0x0b, 0x01, 0x09, 0x00, 0x02, 0x7f, 0x41, 0x05, 0x0c, 0x00, 0x0b, 0x0b]);
        let compiled = compile_all(&module(&bytes)).expect("valid");
        let ops = &compiled[0].ops;
        // The branch to the block lands just past the block, where the function returns.
        assert!(matches!(ops[1], Op::Br { target: 2, keep: 1, height: 0 }), "{ops:?}");
    }
}
