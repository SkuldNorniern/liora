//! A thin layer over MIR: 64-bit registers, doubles, and values in memory.

use lamina::mir::{
    AddressMode, AddressSpace, Block, FloatBinOp, FloatCmpOp, FloatUnOp, Function, Immediate, Instruction, IntBinOp,
    IntCmpOp, MemoryAttrs, MirType, Operand, Parameter, Register, ScalarType, Signature, VirtualReg,
};

pub(super) const I64: MirType = MirType::Scalar(ScalarType::I64);
pub(super) const I32: MirType = MirType::Scalar(ScalarType::I32);
pub(super) const I16: MirType = MirType::Scalar(ScalarType::I16);
pub(super) const F32: MirType = MirType::Scalar(ScalarType::F32);
pub(super) const I8: MirType = MirType::Scalar(ScalarType::I8);
pub(super) const F64: MirType = MirType::Scalar(ScalarType::F64);

/// An integer register or number.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Int {
    Reg(u32),
    Is(i64),
}

pub(super) fn gpr(id: u32) -> Register {
    Register::Virtual(VirtualReg::gpr(id))
}

pub(super) fn fpr(id: u32) -> Register {
    Register::Virtual(VirtualReg::fpr(id))
}

impl From<Int> for Operand {
    fn from(value: Int) -> Self {
        match value {
            Int::Reg(id) => Operand::Register(gpr(id)),
            Int::Is(n) => Operand::Immediate(Immediate::I64(n)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Label(pub u32);

impl Label {
    fn name(self) -> String {
        format!("L{}", self.0)
    }
}

pub(super) struct Emit {
    function: Function,
    block: Option<Block>,
    labels: u32,
}

impl Emit {
    pub fn new(params: &[u32], first: Label) -> Self {
        let params = params.iter().map(|id| Parameter::new(gpr(*id), I64)).collect();
        let mut function = Function::new(Signature::new("f").with_params(params).with_return(I64));
        function.entry = first.name();
        Self { function, block: None, labels: 0 }
    }

    pub fn label(&mut self) -> Label {
        self.labels += 1;
        Label(self.labels - 1)
    }

    /// Goes on in a new block; the one before must have ended.
    pub fn start(&mut self, label: Label) {
        self.close();
        self.block = Some(Block::new(label.name()));
    }

    fn close(&mut self) {
        if let Some(block) = self.block.take() {
            self.function.add_block(block);
        }
    }

    pub fn finish(mut self) -> Function {
        self.close();
        self.function
    }

    fn push(&mut self, instruction: Instruction) {
        if let Some(block) = &mut self.block {
            block.push(instruction);
        }
    }

    pub fn jump(&mut self, to: Label) {
        self.push(Instruction::Jmp { target: to.name() });
    }

    pub fn branch(&mut self, condition: u32, yes: Label, no: Label) {
        self.push(Instruction::Br { cond: gpr(condition), true_target: yes.name(), false_target: no.name() });
    }

    pub fn ret(&mut self, value: Int) {
        self.push(Instruction::Ret { value: Some(value.into()) });
    }

    pub fn copy(&mut self, to: u32, from: Int) {
        self.push(Instruction::Copy { ty: I64, dst: gpr(to), src: from.into() });
    }

    pub fn copy_double(&mut self, to: u32, from: u32) {
        self.push(Instruction::Copy { ty: F64, dst: fpr(to), src: Operand::Register(fpr(from)) });
    }

    pub fn double_constant(&mut self, to: u32, value: f64) {
        self.push(Instruction::Bitcast { from: I64, to: F64, dst: fpr(to), src: Int::Is(value.to_bits() as i64).into() });
    }

    pub fn int(&mut self, op: IntBinOp, to: u32, left: Int, right: Int) {
        self.push(Instruction::IntBinary { op, ty: I64, dst: gpr(to), lhs: left.into(), rhs: right.into() });
    }

    pub fn compare(&mut self, op: IntCmpOp, to: u32, left: Int, right: Int) {
        self.push(Instruction::IntCmp { op, ty: I64, dst: gpr(to), lhs: left.into(), rhs: right.into() });
    }

    pub fn double(&mut self, op: FloatBinOp, to: u32, left: u32, right: u32) {
        self.push(Instruction::FloatBinary { op, ty: F64, dst: fpr(to), lhs: Operand::Register(fpr(left)), rhs: Operand::Register(fpr(right)) });
    }

    pub fn negate_double(&mut self, to: u32, from: u32) {
        self.push(Instruction::FloatUnary { op: FloatUnOp::FNeg, ty: F64, dst: fpr(to), src: Operand::Register(fpr(from)) });
    }

    pub fn square_root(&mut self, to: u32, from: u32) {
        self.push(Instruction::FloatUnary { op: FloatUnOp::FSqrt, ty: F64, dst: fpr(to), src: Operand::Register(fpr(from)) });
    }

    pub fn compare_double(&mut self, op: FloatCmpOp, to: u32, left: u32, right: u32) {
        self.push(Instruction::FloatCmp { op, ty: F64, dst: gpr(to), lhs: Operand::Register(fpr(left)), rhs: Operand::Register(fpr(right)) });
    }

    /// The low 32 bits, sign extended.
    pub fn wrap_int(&mut self, to: u32, from: Int) {
        self.push(Instruction::IntConvert { from: I32, to: I64, signed: true, dst: gpr(to), src: from.into() });
    }

    pub fn int_to_double(&mut self, to: u32, from: Int) {
        self.push(Instruction::IntToFloat { from: I64, to: F64, signed: true, dst: fpr(to), src: from.into() });
    }

    /// Toward zero; what does not fit becomes the nearest end of the range.
    pub fn double_to_int(&mut self, to: u32, from: u32) {
        self.push(Instruction::FloatToInt { from: F64, to: I64, signed: true, dst: gpr(to), src: Operand::Register(fpr(from)) });
    }

    fn address(base: u32, offset: i16) -> AddressMode {
        AddressMode::BaseOffset { address_space: AddressSpace::default(), base: gpr(base), offset }
    }

    pub fn load(&mut self, ty: MirType, to: u32, base: u32, offset: i16) {
        self.push(Instruction::Load { ty, dst: gpr(to), addr: Self::address(base, offset), attrs: MemoryAttrs::default() });
    }

    pub fn load_double(&mut self, to: u32, base: u32, offset: i16) {
        self.push(Instruction::Load { ty: F64, dst: fpr(to), addr: Self::address(base, offset), attrs: MemoryAttrs::default() });
    }

    pub fn store(&mut self, from: Int, base: u32, offset: i16) {
        self.push(Instruction::Store { ty: I64, src: from.into(), addr: Self::address(base, offset), attrs: MemoryAttrs::default() });
    }

    pub fn store_double(&mut self, from: u32, base: u32, offset: i16) {
        self.push(Instruction::Store { ty: F64, src: Operand::Register(fpr(from)), addr: Self::address(base, offset), attrs: MemoryAttrs::default() });
    }

    /// Stores the low part of a register as `ty`.
    pub fn store_part(&mut self, ty: MirType, from: u32, base: u32) {
        self.push(Instruction::Store { ty, src: Operand::Register(gpr(from)), addr: Self::address(base, 0), attrs: MemoryAttrs::default() });
    }

    pub fn load_single(&mut self, to: u32, base: u32) {
        self.push(Instruction::Load { ty: F32, dst: fpr(to), addr: Self::address(base, 0), attrs: MemoryAttrs::default() });
        self.push(Instruction::FloatConvert { from: F32, to: F64, dst: fpr(to), src: Operand::Register(fpr(to)) });
    }

    /// Stores a double, which `spare` may take the place of, in single precision.
    pub fn store_single(&mut self, from: u32, spare: u32, base: u32) {
        self.push(Instruction::FloatConvert { from: F64, to: F32, dst: fpr(spare), src: Operand::Register(fpr(from)) });
        self.push(Instruction::Store { ty: F32, src: Operand::Register(fpr(spare)), addr: Self::address(base, 0), attrs: MemoryAttrs::default() });
    }

    /// Calls a helper: integer arguments, one integer result.
    pub fn call(&mut self, function: usize, arguments: &[Int], result: u32) {
        self.call_at(Int::Is(function as i64), arguments, result);
    }

    /// [`Self::call`] of what is at an address.
    pub fn call_at(&mut self, target: Int, arguments: &[Int], result: u32) {
        self.push(Instruction::CallIndirect {
            target: target.into(),
            arg_types: vec![I64; arguments.len()],
            args: arguments.iter().map(|argument| (*argument).into()).collect(),
            variadic_fixed: None,
            ret: Some(gpr(result)),
            ret_ty: Some(I64),
            ret_aggregate: None,
            arg_aggregates: vec![None; arguments.len()],
        });
    }
}
