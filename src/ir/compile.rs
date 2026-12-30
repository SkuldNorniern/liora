use crate::runtime::JsStr;
use crate::runtime::heap::shapes::name;
use crate::ir::bytecode::{BytecodeChunk, ConstEntry, ExceptionHandler, Opcode};
use crate::ir::hir::*;
use crate::fast_hash::HashMap;

#[derive(Debug)]
pub struct CompiledFunction {
    pub name: Option<String>,
    pub chunk: BytecodeChunk,
}

fn local_operand_size(slot: u32) -> usize {
    if slot < 256 { 2 } else { 3 }
}

fn emit_load_local(code: &mut Vec<u8>, slot: u32) {
    if slot < 256 {
        code.push(Opcode::LoadLocal as u8);
        code.push(slot as u8);
    } else {
        code.push(Opcode::LoadLocal16 as u8);
        code.push((slot & 0xFF) as u8);
        code.push((slot >> 8) as u8);
    }
}

fn emit_store_local(code: &mut Vec<u8>, slot: u32) {
    if slot < 256 {
        code.push(Opcode::StoreLocal as u8);
        code.push(slot as u8);
    } else {
        code.push(Opcode::StoreLocal16 as u8);
        code.push((slot & 0xFF) as u8);
        code.push((slot >> 8) as u8);
    }
}

fn block_bytecode_size(block: &HirBlock, const_start: usize, wide: bool) -> usize {
    let jump = if wide { 5 } else { 3 };
    let mut size = 0;
    let mut idx = const_start;
    for op in &block.ops {
        size += match op {
            HirOp::LoadConst { .. } => {
                let n = const_operand_size(idx);
                idx += 1;
                n
            }
            HirOp::Pop { .. } | HirOp::Dup { .. } | HirOp::Swap { .. } => 1,
            HirOp::LoadLocal { id, .. } | HirOp::StoreLocal { id, .. } => local_operand_size(*id),
            HirOp::LoadThis { .. } | HirOp::BindSuperThis { .. } | HirOp::LoadNewTarget { .. } | HirOp::SetPendingNewTarget { .. } => 1,
            HirOp::Add { .. }
            | HirOp::Concat { .. }
            | HirOp::ToNumeric { .. }
            | HirOp::Increment { .. }
            | HirOp::Negate { .. }
            | HirOp::UnaryPlus { .. }
            | HirOp::Decrement { .. }
            | HirOp::Sub { .. }
            | HirOp::Mul { .. }
            | HirOp::Div { .. }
            | HirOp::Mod { .. }
            | HirOp::Pow { .. }
            | HirOp::Lt { .. }
            | HirOp::Lte { .. }
            | HirOp::Gt { .. }
            | HirOp::Gte { .. }
            | HirOp::StrictEq { .. }
            | HirOp::StrictNotEq { .. }
            | HirOp::Eq { .. }
            | HirOp::NotEq { .. }
            | HirOp::LeftShift { .. }
            | HirOp::RightShift { .. }
            | HirOp::UnsignedRightShift { .. }
            | HirOp::BitwiseAnd { .. }
            | HirOp::BitwiseOr { .. }
            | HirOp::BitwiseXor { .. }
            | HirOp::Instanceof { .. }
            | HirOp::In { .. }
            | HirOp::Not { .. }
            | HirOp::BitwiseNot { .. }
            | HirOp::Typeof { .. }
            | HirOp::Delete { .. } => 1,
            HirOp::NewObject { .. } | HirOp::NewObjectWithProto { .. } | HirOp::NewArray { .. } | HirOp::Append { .. } | HirOp::StepIterator { .. } => {
                1
            }
            HirOp::ArrayOf { .. } => 4,
            HirOp::ObjectOf { keys, .. } => {
                idx += keys.len();
                6
            }
            HirOp::GetProp { .. } | HirOp::SetProp { .. } | HirOp::CheckGlobal { .. } => {
                let n = const_operand_size(idx);
                idx += 1;
                n
            }
            HirOp::GlobalTarget { .. } => {
                idx += 1;
                6
            }
            HirOp::InitGlobal { .. } => {
                idx += 1;
                5
            }
            HirOp::GetPropDyn { .. } | HirOp::SetPropDyn { .. } | HirOp::ToPropertyKey { .. } => 1,
            HirOp::Call { .. } | HirOp::New { .. } => 3,
            HirOp::CallBuiltin { builtin, .. } => if *builtin < 256 { 3 } else { 4 },
            HirOp::CallMethod { .. } | HirOp::NewMethod { .. } => 2,
            HirOp::Rethrow { .. } => 2,
            HirOp::RenewBinding { .. } => 3,
            HirOp::EvalScope { .. } | HirOp::CalleeName { .. } => 0,
            HirOp::LoadCallee { .. } => 1,
            HirOp::DefineNext { .. } => 1,
            HirOp::Yield { .. }
            | HirOp::ResumeIsReturn { .. }
            | HirOp::SuperBase { .. }
            | HirOp::YieldResult { .. }
            | HirOp::MakeGenerator { .. }
            | HirOp::CheckInit { .. }
            | HirOp::Await { .. } => 1,
            HirOp::Declare { .. } => 0,
        };
    }
    size += match &block.terminator {
        HirTerminator::Return { .. } | HirTerminator::Throw { .. } => 1,
        HirTerminator::Jump { .. } => jump,
        HirTerminator::Branch { cond, .. } | HirTerminator::BranchNullish { cond, .. } => {
            local_operand_size(*cond) + jump + jump
        }
    };
    size
}

pub fn hir_to_bytecode(func: &HirFunction) -> CompiledFunction {
    if let Some(chunk) = &func.sealed {
        return CompiledFunction { name: func.name.clone(), chunk: (**chunk).clone() };
    }
    let mut constants = Vec::new();
    for block in &func.blocks {
        for op in &block.ops {
            match op {
                HirOp::LoadConst { value, .. } => {
                    constants.push(match value {
                        HirConst::Bool(b) => ConstEntry::Bool(*b),
                        HirConst::Int(n) => ConstEntry::Int(*n),
                        HirConst::Float(n) => ConstEntry::Float(*n),
                        HirConst::BigInt(s) => ConstEntry::BigInt(s.as_str().into()),
                        HirConst::Null => ConstEntry::Null,
                        HirConst::Undefined => ConstEntry::Undefined,
                        HirConst::String(s) => ConstEntry::String(JsStr::from_carrier(s)),
                        HirConst::Function(i) => ConstEntry::Function(*i as usize),
                        HirConst::Global(s) => ConstEntry::Global(name(s)),
                        HirConst::Uninit => ConstEntry::Uninit,
                    });
                }
                HirOp::GetProp { key, .. } | HirOp::SetProp { key, .. } | HirOp::CheckGlobal { key, .. } | HirOp::GlobalTarget { key, .. } | HirOp::InitGlobal { key, .. } => {
                    constants.push(ConstEntry::String(name(key)));
                }
                HirOp::ObjectOf { keys, .. } => constants.extend(keys.iter().map(|key| ConstEntry::String(name(key)))),
                _ => {}
            }
        }
    }
    let mut block_const_starts: Vec<usize> = vec![0];
    for block in &func.blocks {
        let mut n = 0;
        for op in &block.ops {
            match op {
                HirOp::LoadConst { .. } | HirOp::GetProp { .. } | HirOp::SetProp { .. } | HirOp::CheckGlobal { .. } | HirOp::GlobalTarget { .. } | HirOp::InitGlobal { .. } => n += 1,
                HirOp::ObjectOf { keys, .. } => n += keys.len(),
                _ => {}
            }
        }
        block_const_starts.push(block_const_starts.last().copied().unwrap_or(0) + n);
    }
    // Jumps carry 16-bit offsets unless the function is too long for them.
    let narrow_size: usize = func
        .blocks
        .iter()
        .enumerate()
        .map(|(i, block)| block_bytecode_size(block, block_const_starts[i], false))
        .sum();
    let wide = narrow_size > i16::MAX as usize - 64;
    let mut block_offsets: Vec<usize> = vec![0];
    for (i, block) in func.blocks.iter().enumerate() {
        let const_start = block_const_starts[i];
        let size = block_bytecode_size(block, const_start, wide);
        block_offsets.push(block_offsets.last().copied().unwrap_or(0) + size);
    }
    // A jump to `target`: the opcode, then the offset from after it.
    let emit_jump = |code: &mut Vec<u8>, narrow: Opcode, wide_op: Opcode, target: usize| {
        if wide {
            code.push(wide_op as u8);
            let rel = target as i64 - (code.len() + 4) as i64;
            code.extend_from_slice(&(rel as i32).to_le_bytes());
        } else {
            code.push(narrow as u8);
            let rel = target as i32 - (code.len() + 2) as i32;
            code.extend_from_slice(&(rel as i16).to_le_bytes());
        }
    };

    let mut code = Vec::new();
    let mut const_idx = 0;
    let mut positions: Vec<(u32, u32, u32)> = Vec::new();
    let mut eval_scopes: Vec<super::bytecode::EvalSite> = Vec::new();
    let mut callee_names: Vec<(u32, JsStr)> = Vec::new();

    for block in func.blocks.iter() {
        for op in &block.ops {
            let start = op.span().start;
            let here = (start.line as u32, start.column as u32);
            if here.0 > 0 && positions.last().is_none_or(|(_, line, column)| (*line, *column) != here) {
                positions.push((code.len() as u32, here.0, here.1));
            }
            match op {
                HirOp::LoadConst { .. } => {
                    let idx = const_idx;
                    const_idx += 1;
                    emit_const_op(&mut code, idx, Opcode::PushConst, Opcode::PushConst16, Opcode::PushConst32);
                }
                HirOp::Pop { .. } => {
                    code.push(Opcode::Pop as u8);
                }
                HirOp::Dup { .. } => {
                    code.push(Opcode::Dup as u8);
                }
                HirOp::Swap { .. } => {
                    code.push(Opcode::Swap as u8);
                }
                HirOp::LoadLocal { id, .. } => {
                    emit_load_local(&mut code, *id);
                }
                HirOp::StoreLocal { id, .. } => {
                    emit_store_local(&mut code, *id);
                }
                HirOp::LoadThis { .. } => {
                    code.push(Opcode::LoadThis as u8);
                }
                HirOp::LoadNewTarget { .. } => code.push(Opcode::LoadNewTarget as u8),
                HirOp::SetPendingNewTarget { .. } => code.push(Opcode::SetPendingNewTarget as u8),
                HirOp::BindSuperThis { .. } => {
                    code.push(Opcode::BindSuperThis as u8);
                }
                HirOp::Add { .. } => code.push(Opcode::Add as u8),
                HirOp::Concat { .. } => code.push(Opcode::Concat as u8),
                HirOp::ToNumeric { .. } => code.push(Opcode::ToNumeric as u8),
                HirOp::Increment { .. } => code.push(Opcode::Increment as u8),
                HirOp::Negate { .. } => code.push(Opcode::Negate as u8),
                HirOp::UnaryPlus { .. } => code.push(Opcode::UnaryPlus as u8),
                HirOp::Decrement { .. } => code.push(Opcode::Decrement as u8),
                HirOp::Sub { .. } => code.push(Opcode::Sub as u8),
                HirOp::Mul { .. } => code.push(Opcode::Mul as u8),
                HirOp::Div { .. } => code.push(Opcode::Div as u8),
                HirOp::Mod { .. } => code.push(Opcode::Mod as u8),
                HirOp::Pow { .. } => code.push(Opcode::Pow as u8),
                HirOp::Lt { .. } => code.push(Opcode::Lt as u8),
                HirOp::Lte { .. } => code.push(Opcode::Lte as u8),
                HirOp::Gt { .. } => code.push(Opcode::Gt as u8),
                HirOp::Gte { .. } => code.push(Opcode::Gte as u8),
                HirOp::StrictEq { .. } => code.push(Opcode::StrictEq as u8),
                HirOp::StrictNotEq { .. } => code.push(Opcode::StrictNotEq as u8),
                HirOp::Eq { .. } => code.push(Opcode::Eq as u8),
                HirOp::NotEq { .. } => code.push(Opcode::NotEq as u8),
                HirOp::LeftShift { .. } => code.push(Opcode::LeftShift as u8),
                HirOp::RightShift { .. } => code.push(Opcode::RightShift as u8),
                HirOp::UnsignedRightShift { .. } => code.push(Opcode::UnsignedRightShift as u8),
                HirOp::BitwiseAnd { .. } => code.push(Opcode::BitwiseAnd as u8),
                HirOp::BitwiseOr { .. } => code.push(Opcode::BitwiseOr as u8),
                HirOp::BitwiseXor { .. } => code.push(Opcode::BitwiseXor as u8),
                HirOp::Instanceof { .. } => code.push(Opcode::Instanceof as u8),
                HirOp::In { .. } => code.push(Opcode::In as u8),
                HirOp::Delete { .. } => code.push(Opcode::Delete as u8),
                HirOp::Not { .. } => code.push(Opcode::Not as u8),
                HirOp::BitwiseNot { .. } => code.push(Opcode::BitwiseNot as u8),
                HirOp::Typeof { .. } => code.push(Opcode::Typeof as u8),
                HirOp::NewObject { .. } => code.push(Opcode::NewObject as u8),
                HirOp::NewObjectWithProto { .. } => code.push(Opcode::NewObjectWithProto as u8),
                HirOp::NewArray { .. } => code.push(Opcode::NewArray as u8),
                HirOp::Append { .. } => code.push(Opcode::Append as u8),
                HirOp::ArrayOf { taken, total, .. } => {
                    code.extend([Opcode::ArrayOf as u8, *taken]);
                    code.extend_from_slice(&total.to_le_bytes());
                }
                HirOp::ObjectOf { keys, .. } => {
                    code.extend([Opcode::ObjectOf as u8, keys.len() as u8]);
                    code.extend_from_slice(&(const_idx as u32).to_le_bytes());
                    const_idx += keys.len();
                }
                HirOp::StepIterator { .. } => code.push(Opcode::StepIterator as u8),
                HirOp::CheckGlobal { .. } => {
                    let idx = const_idx;
                    const_idx += 1;
                    emit_const_op(&mut code, idx, Opcode::CheckGlobal, Opcode::CheckGlobal16, Opcode::CheckGlobal32);
                }
                HirOp::GlobalTarget { mode, .. } => {
                    let idx = const_idx;
                    const_idx += 1;
                    code.push(Opcode::GlobalTarget as u8);
                    code.extend_from_slice(&(idx as u32).to_le_bytes());
                    code.push(*mode as u8);
                }
                HirOp::InitGlobal { .. } => {
                    let idx = const_idx;
                    const_idx += 1;
                    code.push(Opcode::InitGlobal as u8);
                    code.extend_from_slice(&(idx as u32).to_le_bytes());
                }
                HirOp::GetProp { .. } => {
                    let idx = const_idx;
                    const_idx += 1;
                    emit_const_op(&mut code, idx, Opcode::GetProp, Opcode::GetProp16, Opcode::GetProp32);
                }
                HirOp::SetProp { .. } => {
                    let idx = const_idx;
                    const_idx += 1;
                    emit_const_op(&mut code, idx, Opcode::SetProp, Opcode::SetProp16, Opcode::SetProp32);
                }
                HirOp::GetPropDyn { .. } => code.push(Opcode::GetPropDyn as u8),
                HirOp::ToPropertyKey { .. } => code.push(Opcode::ToPropertyKey as u8),
                HirOp::SetPropDyn { .. } => code.push(Opcode::SetPropDyn as u8),
                HirOp::Call {
                    func_index, argc, ..
                } => {
                    code.push(Opcode::Call as u8);
                    code.push((*func_index).min(255) as u8);
                    code.push((*argc).min(255) as u8);
                }
                HirOp::CallBuiltin { builtin, argc, .. } => {
                    if let Ok(id) = u8::try_from(*builtin) {
                        code.push(Opcode::CallBuiltin as u8);
                        code.push(id);
                    } else {
                        code.push(Opcode::CallBuiltin16 as u8);
                        code.extend_from_slice(&builtin.to_le_bytes());
                    }
                    code.push((*argc).min(255) as u8);
                }
                HirOp::CallMethod { argc, .. } => {
                    code.push(Opcode::CallMethod as u8);
                    code.push((*argc).min(255) as u8);
                }
                HirOp::NewMethod { argc, .. } => {
                    code.push(Opcode::NewMethod as u8);
                    code.push((*argc).min(255) as u8);
                }
                HirOp::New {
                    func_index, argc, ..
                } => {
                    code.push(Opcode::New as u8);
                    code.push((*func_index).min(255) as u8);
                    code.push((*argc).min(255) as u8);
                }
                HirOp::Rethrow { slot, .. } => {
                    if let Ok(slot8) = u8::try_from(*slot) {
                        code.push(Opcode::Rethrow as u8);
                        code.push(slot8);
                    } else {
                        code.push(Opcode::Rethrow16 as u8);
                        code.extend_from_slice(&(*slot as u16).to_le_bytes());
                    }
                }
                HirOp::LoadCallee { .. } => code.push(Opcode::LoadCallee as u8),
                HirOp::DefineNext { .. } => code.push(Opcode::DefineNext as u8),
                HirOp::EvalScope { aliases, lexical, foreign, fixed, flags, .. } => {
                    eval_scopes.push((code.len() as u32, *flags, aliases.clone(), lexical.clone(), foreign.clone(), fixed.clone()));
                }
                HirOp::CalleeName { text, .. } => {
                    callee_names.push((code.len() as u32, name(text)));
                }
                HirOp::RenewBinding { slot, .. } => {
                    code.push(Opcode::RenewBinding as u8);
                    code.extend_from_slice(&(*slot as u16).to_le_bytes());
                }
                HirOp::Yield { .. } => {
                    code.push(Opcode::Yield as u8);
                }
                HirOp::ResumeIsReturn { .. } => {
                    code.push(Opcode::ResumeIsReturn as u8);
                }
                HirOp::SuperBase { is_static, .. } => code.push(if *is_static { Opcode::SuperBaseStatic } else { Opcode::SuperBase } as u8),
                HirOp::CheckInit { .. } => code.push(Opcode::CheckInit as u8),
                HirOp::Declare { .. } => {}
                HirOp::YieldResult { .. } => {
                    code.push(Opcode::YieldResult as u8);
                }
                HirOp::MakeGenerator { .. } => {
                    code.push(Opcode::MakeGenerator as u8);
                }
                HirOp::Await { .. } => {
                    code.push(Opcode::Await as u8);
                }
            }
        }
        match &block.terminator {
            HirTerminator::Return { .. } => {
                code.push(Opcode::Return as u8);
            }
            HirTerminator::Throw { .. } => {
                code.push(Opcode::Throw as u8);
            }
            HirTerminator::Jump { target } => {
                let target_offset = block_offsets.get(*target as usize).copied().unwrap_or(0);
                emit_jump(&mut code, Opcode::Jump, Opcode::JumpWide, target_offset);
            }
            HirTerminator::Branch {
                cond,
                then_block,
                else_block,
            } => {
                emit_load_local(&mut code, *cond);
                let else_offset = block_offsets
                    .get(*else_block as usize)
                    .copied()
                    .unwrap_or(0);
                emit_jump(&mut code, Opcode::JumpIfFalse, Opcode::JumpIfFalseWide, else_offset);
                let then_offset = block_offsets
                    .get(*then_block as usize)
                    .copied()
                    .unwrap_or(0);
                emit_jump(&mut code, Opcode::Jump, Opcode::JumpWide, then_offset);
            }
            HirTerminator::BranchNullish {
                cond,
                then_block,
                else_block,
            } => {
                emit_load_local(&mut code, *cond);
                let then_offset = block_offsets
                    .get(*then_block as usize)
                    .copied()
                    .unwrap_or(0);
                emit_jump(&mut code, Opcode::JumpIfNullish, Opcode::JumpIfNullishWide, then_offset);
                let else_offset = block_offsets
                    .get(*else_block as usize)
                    .copied()
                    .unwrap_or(0);
                emit_jump(&mut code, Opcode::Jump, Opcode::JumpWide, else_offset);
            }
        }
    }

    let handlers: Box<[ExceptionHandler]> = func
        .exception_regions
        .iter()
        .map(|r| {
            let try_start = block_offsets
                .get(r.try_entry_block as usize)
                .copied()
                .unwrap_or(0) as u32;
            let try_end = block_offsets
                .get(r.handler_block as usize)
                .copied()
                .unwrap_or(code.len()) as u32;
            let handler_pc = try_end;
            ExceptionHandler {
                try_start,
                try_end,
                handler_pc,
                catch_slot: r.catch_slot,
                is_finally: r.is_finally,
            }
        })
        .collect();

    CompiledFunction {
        name: func.name.clone(),
        chunk: BytecodeChunk {
            code: code.into(),
            constants: constants.into(),
            num_locals: func.num_locals,
            named_locals: func.named_locals.iter().map(|(local, slot)| (name(local), *slot)).collect(),
            mapped_arguments_slots: mapped_arguments_slots(func).into(),
            captured_names: func.captured_names.iter().map(|captured| name(captured)).collect(),
            rest_param_index: func.rest_param_index,
            param_slots: func.params.len() as u32,
            handlers,
            // An arrow function sees the enclosing function's.
            arguments_slot: func
                .named_locals
                .iter()
                .find_map(|(n, s)| (n == "arguments" && !func.captured_names.contains(n) && !func.params.iter().any(|param| param == "arguments")).then_some(*s)),
            is_generator: func.is_generator,
            is_async: func.is_async,
            no_construct: func.no_construct,
            derived_constructor: func.derived_constructor,
            class_constructor: func.class_constructor,
            positions: positions.into(),
            eval_scopes: eval_scopes.into(),
            callee_names: callee_names.into(),
            is_strict: func.is_strict,
            unmapped_arguments: func.is_strict || !func.has_simple_parameter_list,
            source_span: func.source_span.map(|(start, end)| crate::ir::bytecode::FunctionSource { start, end, text: func.source_text.clone(), native: false }),
            length: func.length,
            given_name: func.given_name.clone(),
            capture_slots: Default::default(),
            later: None,
            binds_first: func.blocks.iter().flat_map(|block| &block.ops).any(|op| matches!(op, HirOp::MakeGenerator { .. })),
            native: Default::default(),
        },
    }
}

fn mapped_arguments_slots(func: &HirFunction) -> Vec<Option<u32>> {
    if func.is_strict || !func.has_simple_parameter_list {
        return Vec::new();
    }
    let slots_by_name: HashMap<&str, u32> = func
        .named_locals
        .iter()
        .map(|(name, slot)| (name.as_str(), *slot))
        .collect();
    func.params
        .iter()
        .map(|param_name| slots_by_name.get(param_name.as_str()).copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Position;
    use crate::ir::hir::HirBlock;

    #[test]
    fn wide_builtin_calls_compile_disassemble_and_execute() {
        let script = crate::driver::Driver::ast("function main() { return 1; }").unwrap();
        let mut functions = crate::ir::lower_script(&script).unwrap();
        let function = functions.iter_mut().find(|f| f.name.as_deref() == Some("main")).unwrap();
        let id = crate::runtime::builtins::resolve("TypedArray", "isView").unwrap();
        assert!(id > 255, "needs a builtin id beyond one byte");
        function.blocks[0].ops = vec![HirOp::CallBuiltin {
            builtin: id as u16, argc: 0, span: crate::diagnostics::Span::point(crate::diagnostics::Position::start()),
        }];
        let compiled = hir_to_bytecode(function);
        assert_eq!(compiled.chunk.code[0], Opcode::CallBuiltin16 as u8);
        let text = crate::ir::disassemble_compiled(std::slice::from_ref(&compiled));
        assert!(text.contains("TypedArray.isView"), "{text}");
        assert!(matches!(crate::vm::interpret(&compiled.chunk), Ok(crate::vm::Completion::Return(crate::runtime::Value::Bool(false)))));
    }

    #[test]
    fn rethrow_past_slot_255_uses_the_wide_form() {
        let script = crate::driver::Driver::ast("function main() { return 1; }").unwrap();
        let mut functions = crate::ir::lower_script(&script).unwrap();
        let function = functions.iter_mut().find(|f| f.name.as_deref() == Some("main")).unwrap();
        let span = crate::diagnostics::Span::point(crate::diagnostics::Position::start());
        function.blocks[0].ops = vec![HirOp::Rethrow { slot: 300, span }];
        let compiled = hir_to_bytecode(function);
        assert_eq!(compiled.chunk.code[0], Opcode::Rethrow16 as u8);
        assert_eq!(&compiled.chunk.code[1..3], &300u16.to_le_bytes());
    }

    #[test]
    fn compile_push_return() {
        let span = crate::diagnostics::Span::point(Position::start());
        let func = HirFunction {
            name: Some("main".to_string()),
            params: vec![],
            is_strict: false,
            source_span: None,
            source_text: None,
            has_simple_parameter_list: true,
            num_locals: 0,
            named_locals: vec![],
            captured_names: vec![],
            rest_param_index: None,
            entry_block: 0,
            blocks: vec![HirBlock {
                id: 0,
                ops: vec![HirOp::LoadConst {
                    value: HirConst::Int(42),
                    span,
                }],
                terminator: HirTerminator::Return { span },
            }],
            exception_regions: vec![],
            is_generator: false,
            is_async: false,
            length: 0,
            no_construct: false,
            derived_constructor: false,
            class_constructor: false,
            given_name: None,
            sealed: None,
            calls_by_index: false,
        };
        let cf = hir_to_bytecode(&func);
        assert_eq!(cf.chunk.constants.len(), 1);
        assert!(cf.chunk.code.len() >= 3);
        assert_eq!(cf.chunk.code[0], Opcode::PushConst as u8);
        assert_eq!(cf.chunk.code[cf.chunk.code.len() - 1], Opcode::Return as u8);
    }

    #[test]
    fn compile_uses_local16_for_large_slot_ops() {
        let span = crate::diagnostics::Span::point(Position::start());
        let func = HirFunction {
            name: Some("main".to_string()),
            params: vec![],
            is_strict: false,
            source_span: None,
            source_text: None,
            has_simple_parameter_list: true,
            num_locals: 300,
            named_locals: vec![],
            captured_names: vec![],
            rest_param_index: None,
            entry_block: 0,
            blocks: vec![HirBlock {
                id: 0,
                ops: vec![
                    HirOp::LoadConst {
                        value: HirConst::Int(7),
                        span,
                    },
                    HirOp::StoreLocal { id: 260, span },
                    HirOp::LoadLocal { id: 260, span },
                ],
                terminator: HirTerminator::Return { span },
            }],
            exception_regions: vec![],
            is_generator: false,
            is_async: false,
            length: 0,
            no_construct: false,
            derived_constructor: false,
            class_constructor: false,
            given_name: None,
            sealed: None,
            calls_by_index: false,
        };

        let cf = hir_to_bytecode(&func);
        assert_eq!(cf.chunk.code[0], Opcode::PushConst as u8);
        assert_eq!(cf.chunk.code[2], Opcode::StoreLocal16 as u8);
        assert_eq!(cf.chunk.code[3], 4);
        assert_eq!(cf.chunk.code[4], 1);
        assert_eq!(cf.chunk.code[5], Opcode::LoadLocal16 as u8);
        assert_eq!(cf.chunk.code[6], 4);
        assert_eq!(cf.chunk.code[7], 1);
    }

    #[test]
    fn compile_branch_uses_local16_for_large_cond_slot() {
        let span = crate::diagnostics::Span::point(Position::start());
        let func = HirFunction {
            name: Some("main".to_string()),
            params: vec![],
            is_strict: false,
            source_span: None,
            source_text: None,
            has_simple_parameter_list: true,
            num_locals: 350,
            named_locals: vec![],
            captured_names: vec![],
            rest_param_index: None,
            entry_block: 0,
            blocks: vec![
                HirBlock {
                    id: 0,
                    ops: vec![],
                    terminator: HirTerminator::Branch {
                        cond: 300,
                        then_block: 1,
                        else_block: 2,
                    },
                },
                HirBlock {
                    id: 1,
                    ops: vec![HirOp::LoadConst {
                        value: HirConst::Int(1),
                        span,
                    }],
                    terminator: HirTerminator::Return { span },
                },
                HirBlock {
                    id: 2,
                    ops: vec![HirOp::LoadConst {
                        value: HirConst::Int(0),
                        span,
                    }],
                    terminator: HirTerminator::Return { span },
                },
            ],
            exception_regions: vec![],
            is_generator: false,
            is_async: false,
            length: 0,
            no_construct: false,
            derived_constructor: false,
            class_constructor: false,
            given_name: None,
            sealed: None,
            calls_by_index: false,
        };

        let cf = hir_to_bytecode(&func);
        assert_eq!(cf.chunk.code[0], Opcode::LoadLocal16 as u8);
        assert_eq!(cf.chunk.code[1], 44);
        assert_eq!(cf.chunk.code[2], 1);
    }
}

/// Bytes an instruction spends on a constant index: the opcode plus a
/// one-, two- or four-byte operand, by the index's size.
fn const_operand_size(idx: usize) -> usize {
    if idx < 256 {
        2
    } else if idx < 65536 {
        3
    } else {
        5
    }
}

/// Emits a constant-index instruction in the narrowest form that fits `idx`.
fn emit_const_op(code: &mut Vec<u8>, idx: usize, short: Opcode, medium: Opcode, wide: Opcode) {
    if idx < 256 {
        code.push(short as u8);
        code.push(idx as u8);
    } else if idx < 65536 {
        code.push(medium as u8);
        code.extend_from_slice(&(idx as u16).to_le_bytes());
    } else {
        code.push(wide as u8);
        code.extend_from_slice(&(idx as u32).to_le_bytes());
    }
}
