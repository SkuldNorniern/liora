//! The bytecode of a program's functions, compiled on first use.
//!
//! Lowering already compiles nested functions, to keep memory low. An outer
//! function's bytecode is built the first time the interpreter (or the JIT)
//! asks for it.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use crate::ir::bytecode::{BytecodeChunk, ConstEntry, attach_source};
use crate::ir::{HirFunction, hir_to_bytecode};
use crate::runtime::JsStr;
use crate::runtime::heap::shapes::name;

/// Where a function's bytecode comes from, and how to finish it once built.
#[derive(Debug, Clone)]
pub struct PendingChunk {
    pub hir: HirFunction,
    /// Index of this function's script within the program's function table.
    pub base: usize,
    /// The source text of the script, for diagnostics and `toString`.
    pub text: Option<Rc<str>>,
    /// Engine code keeps its text but is shown as native code.
    pub native: bool,
}

#[derive(Debug, Clone)]
struct Slot {
    chunk: OnceCell<Rc<BytecodeChunk>>,
    pending: RefCell<Option<Box<PendingChunk>>>,
    length: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ChunkTable {
    slots: Vec<Slot>,
}

impl ChunkTable {
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The bytecode of function `index`, compiling it if this is its first use.
    pub fn get(&self, index: usize) -> Option<&BytecodeChunk> {
        self.shared(index).map(|chunk| &**chunk)
    }

    /// The same bytecode, as the closures of the function share it.
    pub fn shared(&self, index: usize) -> Option<&Rc<BytecodeChunk>> {
        let slot = self.slots.get(index)?;
        Some(slot.chunk.get_or_init(|| {
            let pending = slot.pending.borrow_mut().take().expect("a lazy chunk keeps its source until built");
            Rc::new(build(*pending))
        }))
    }

    /// The variables function `index` captures, known without compiling it.
    pub fn captured_names(&self, index: usize) -> Option<Box<[JsStr]>> {
        let slot = self.slots.get(index)?;
        match slot.chunk.get() {
            Some(chunk) => Some(chunk.captured_names.clone()),
            None => slot.pending.borrow().as_ref().map(|pending| pending.hir.captured_names.iter().map(|captured| name(captured)).collect()),
        }
    }

    /// The `length` of function `index`, known without compiling it.
    pub fn length(&self, index: usize) -> Option<u32> {
        self.slots.get(index).map(|slot| slot.length)
    }

    pub fn push(&mut self, chunk: BytecodeChunk) {
        let length = chunk.length;
        self.slots.push(Slot { chunk: OnceCell::from(Rc::new(chunk)), pending: RefCell::new(None), length });
    }

    pub fn push_pending(&mut self, pending: PendingChunk) {
        if pending.hir.sealed.is_some() {
            self.push(build(pending));
            return;
        }
        let length = pending.hir.length;
        self.slots.push(Slot { chunk: OnceCell::new(), pending: RefCell::new(Some(Box::new(pending))), length });
    }
}

impl From<Vec<BytecodeChunk>> for ChunkTable {
    fn from(chunks: Vec<BytecodeChunk>) -> Self {
        let mut table = ChunkTable::default();
        for chunk in chunks {
            table.push(chunk);
        }
        table
    }
}

/// Compiles a pending function and finishes it for its script.
fn build(mut pending: PendingChunk) -> BytecodeChunk {
    let mut chunk = match pending.hir.sealed.take() {
        Some(chunk) => *chunk,
        None => hir_to_bytecode(&pending.hir).chunk,
    };
    if pending.native {
        // Engine code keeps its text for diagnostics; `toString` still shows native code.
        if let (Some(source), Some(text)) = (chunk.source_span.as_mut(), pending.text.as_ref()) {
            source.text = Some(Rc::clone(text));
            source.native = true;
        }
    } else if let Some(text) = pending.text.as_ref() {
        attach_source(std::iter::once(&mut chunk), text);
    }
    for constant in &mut chunk.constants {
        if let ConstEntry::Function(index) = constant {
            *index += pending.base;
        }
    }
    chunk
}
