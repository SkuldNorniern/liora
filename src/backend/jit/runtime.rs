use lamina::ir::builder::var;
use lamina::ir::instruction::{BinaryOp, CmpOp};
use lamina::ir::{IRBuilder, PrimitiveType, Type, builder::i64};
use lamina::mir::codegen::from_ir_for_target;
use lamina::runtime::{RuntimeResult, compile_to_runtime};
use lamina::target::Target;

use super::error::BackendError;

pub fn build_constant_main_module(value: i64) -> lamina::ir::Module<'static> {
    let mut builder = IRBuilder::new();
    builder
        .function("main", Type::Primitive(PrimitiveType::I64))
        .export()
        .ret(Type::Primitive(PrimitiveType::I64), i64(value));
    builder.build()
}

pub fn build_loop_sum_module(limit: u32) -> lamina::ir::Module<'static> {
    let limit_i64 = limit as i64;

    let mut builder = IRBuilder::new();
    builder
        .function("main", Type::Primitive(PrimitiveType::I64))
        .export()
        .block("entry")
        .copy("sum", Type::Primitive(PrimitiveType::I64), i64(0))
        .copy("i", Type::Primitive(PrimitiveType::I64), i64(1))
        .jump("loop")
        .block("loop")
        .binary(
            BinaryOp::Add,
            "sum_new",
            PrimitiveType::I64,
            var("sum"),
            var("i"),
        )
        .binary(BinaryOp::Add, "i_new", PrimitiveType::I64, var("i"), i64(1))
        .cmp(
            CmpOp::Gt,
            "cond",
            PrimitiveType::I64,
            var("i_new"),
            i64(limit_i64),
        )
        // Each predecessor assigns the values the loop header reads.
        .copy("sum", Type::Primitive(PrimitiveType::I64), var("sum_new"))
        .copy("i", Type::Primitive(PrimitiveType::I64), var("i_new"))
        .branch(var("cond"), "exit", "loop")
        .block("exit")
        .ret(Type::Primitive(PrimitiveType::I64), var("sum_new"));

    builder.build()
}

fn compile_module_to_runtime_result(
    module: &lamina::ir::Module<'static>,
) -> Result<RuntimeResult, BackendError> {
    let target = host_target()?;
    let mir_module = from_ir_for_target(module, "jit", target.architecture.data_layout())
        .map_err(|e| BackendError::Lamina(e.into()))?;
    compile_to_runtime(
        &mir_module,
        target.architecture,
        target.operating_system,
        Some("main"),
    )
    .map_err(BackendError::Lamina)
}

/// The machine Liora runs on; JIT output only suits it.
pub fn host_target() -> Result<Target, BackendError> {
    Target::detect_host().map_err(BackendError::Process)
}

pub struct CompiledChunk {
    runtime: RuntimeResult,
    entry: unsafe extern "C" fn() -> i64,
}

impl CompiledChunk {
    pub fn from_module(module: &lamina::ir::Module<'static>) -> Result<Self, BackendError> {
        let runtime = compile_module_to_runtime_result(module)?;
        if runtime.function_ptr.is_null() {
            return Err(BackendError::Process(
                "runtime JIT returned a null function pointer".to_string(),
            ));
        }
        let entry = unsafe {
            std::mem::transmute::<*const u8, unsafe extern "C" fn() -> i64>(runtime.function_ptr)
        };
        Ok(Self { runtime, entry })
    }

    pub fn invoke(&self) -> i64 {
        let _keep_alive = &self.runtime;
        unsafe { (self.entry)() }
    }
}

pub struct CompiledChunkBinary {
    runtime: RuntimeResult,
    entry: unsafe extern "C" fn(i64, i64) -> i64,
}

impl CompiledChunkBinary {
    pub fn from_module(module: &lamina::ir::Module<'static>) -> Result<Self, BackendError> {
        let runtime = compile_module_to_runtime_result(module)?;
        if runtime.function_ptr.is_null() {
            return Err(BackendError::Process(
                "runtime JIT returned a null function pointer".to_string(),
            ));
        }
        let entry = unsafe {
            std::mem::transmute::<*const u8, unsafe extern "C" fn(i64, i64) -> i64>(
                runtime.function_ptr,
            )
        };
        Ok(Self { runtime, entry })
    }

    pub fn invoke(&self, arg0: i64, arg1: i64) -> i64 {
        let _keep_alive = &self.runtime;
        unsafe { (self.entry)(arg0, arg1) }
    }
}

pub struct CompiledChunkUnary {
    runtime: RuntimeResult,
    entry: unsafe extern "C" fn(i64) -> i64,
}

impl CompiledChunkUnary {
    pub fn from_module(module: &lamina::ir::Module<'static>) -> Result<Self, BackendError> {
        let runtime = compile_module_to_runtime_result(module)?;
        if runtime.function_ptr.is_null() {
            return Err(BackendError::Process(
                "runtime JIT returned a null function pointer".to_string(),
            ));
        }
        let entry = unsafe {
            std::mem::transmute::<*const u8, unsafe extern "C" fn(i64) -> i64>(runtime.function_ptr)
        };
        Ok(Self { runtime, entry })
    }

    pub fn invoke(&self, arg: i64) -> i64 {
        let _keep_alive = &self.runtime;
        unsafe { (self.entry)(arg) }
    }
}
