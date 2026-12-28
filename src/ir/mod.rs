pub(crate) mod annex_b;
mod bindings;
pub mod bytecode;
pub mod compile;
pub mod disasm;
pub mod hir;
pub mod later;
pub mod lower;
pub mod pipeline;
mod scalar;

pub use bytecode::{BytecodeChunk, ConstEntry, Opcode};
pub use compile::{CompiledFunction, hir_to_bytecode};
pub use disasm::disassemble;
pub use hir::HirFunction;
pub use lower::{LowerError, script_to_hir, script_to_hir_with_globals};
pub use pipeline::{compile_functions, compile_script, disassemble_compiled, lower_script, lower_script_with_globals};
