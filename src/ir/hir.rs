use crate::diagnostics::Span;

#[derive(Debug, Clone)]
pub struct ExceptionRegion {
    pub try_entry_block: HirBlockId,
    pub handler_block: HirBlockId,
    pub catch_slot: u32,
    pub is_finally: bool,
}

#[derive(Debug, Clone)]
pub struct HirFunction {
    pub name: Option<String>,
    /// The function's `name` when it is not the one its own text shows.
    pub given_name: Option<std::rc::Rc<str>>,
    pub params: Vec<String>,
    pub is_strict: bool,
    /// Byte range of the function in its source text, for `toString`.
    pub source_span: Option<(u32, u32)>,
    /// The text of the source file the function came from (`source_span` indexes it).
    pub source_text: Option<std::rc::Rc<str>>,
    pub has_simple_parameter_list: bool,
    pub num_locals: u32,
    pub named_locals: Vec<(String, u32)>,
    pub captured_names: Vec<String>,
    pub rest_param_index: Option<u32>,
    pub entry_block: HirBlockId,
    pub blocks: Vec<HirBlock>,
    pub exception_regions: Vec<ExceptionRegion>,
    pub is_generator: bool,
    pub is_async: bool,
    /// `length`: the parameters before the first default or rest.
    pub length: u32,
    /// An arrow function or a method: `new` on it throws and it has no `prototype`.
    pub no_construct: bool,
    pub derived_constructor: bool,
    pub class_constructor: bool,
    /// The bytecode, once [`HirFunction::seal`] made it; `blocks` is empty from then on.
    pub sealed: Option<Box<super::bytecode::BytecodeChunk>>,
    /// Whether a sealed function calls another by its index.
    pub calls_by_index: bool,
}

impl HirFunction {
    /// Replaces the ops with their bytecode, which is several times smaller: a script
    /// can hold tens of thousands of functions.
    pub fn seal(mut self) -> Self {
        if self.sealed.is_none() {
            self.calls_by_index = self.has_indexed_calls();
            self.sealed = Some(Box::new(super::hir_to_bytecode(&self).chunk));
            self.blocks = Vec::new();
            self.named_locals = Vec::new();
            self.params = Vec::new();
        }
        self
    }

    pub fn has_indexed_calls(&self) -> bool {
        self.calls_by_index
            || self.blocks.iter().flat_map(|block| &block.ops).any(|op| matches!(op, HirOp::Call { .. } | HirOp::New { .. }))
    }
}

pub type HirBlockId = u32;

#[derive(Debug, Clone)]
pub struct HirBlock {
    pub id: HirBlockId,
    pub ops: Vec<HirOp>,
    pub terminator: HirTerminator,
}

#[derive(Debug, Clone)]
pub enum HirOp {
    LoadConst {
        value: HirConst,
        span: Span,
    },
    LoadLocal {
        id: u32,
        span: Span,
    },
    StoreLocal {
        id: u32,
        span: Span,
    },
    LoadThis {
        span: Span,
    },
    /// Pops a `super(...)` result and rebinds the frame's `this` to it, pushing the new `this`.
    BindSuperThis {
        span: Span,
    },
    /// Pushes the `new.target` of the running frame (`undefined` when called).
    LoadNewTarget {
        span: Span,
    },
    /// Pops the value a `super(...)` call passes on as `new.target`.
    SetPendingNewTarget {
        span: Span,
    },
    Add {
        span: Span,
    },
    Sub {
        span: Span,
    },
    Mul {
        span: Span,
    },
    Div {
        span: Span,
    },
    Mod {
        span: Span,
    },
    Pow {
        span: Span,
    },
    Lt {
        span: Span,
    },
    Lte {
        span: Span,
    },
    Gt {
        span: Span,
    },
    Gte {
        span: Span,
    },
    StrictEq {
        span: Span,
    },
    StrictNotEq {
        span: Span,
    },
    Eq {
        span: Span,
    },
    NotEq {
        span: Span,
    },
    LeftShift {
        span: Span,
    },
    RightShift {
        span: Span,
    },
    UnsignedRightShift {
        span: Span,
    },
    BitwiseAnd {
        span: Span,
    },
    BitwiseOr {
        span: Span,
    },
    BitwiseXor {
        span: Span,
    },
    Instanceof {
        span: Span,
    },
    In {
        span: Span,
    },
    Not {
        span: Span,
    },
    /// Joins a template's parts: the top value converts to a string.
    Concat { span: Span },
    /// Converts the top value to a number or BigInt.
    ToNumeric { span: Span },
    /// Adds one to the numeric value of the top.
    Increment { span: Span },
    Negate { span: Span },
    UnaryPlus { span: Span },
    /// Takes one from the numeric value of the top.
    Decrement { span: Span },
    BitwiseNot {
        span: Span,
    },
    Typeof {
        span: Span,
    },
    Delete {
        span: Span,
    },
    NewObject {
        span: Span,
    },
    NewObjectWithProto {
        span: Span,
    },
    NewArray {
        span: Span,
    },
    /// Pops an iterator; pushes its next value and whether it gave one. A built-in iterator that
    /// has one gives it; any other is left where it is, for its `next` to be called. Without a
    /// value, `true` takes the place of it when the iterator has nothing left.
    StepIterator {
        span: Span,
    },
    /// Pops a value and adds it to the array below it, which stays.
    /// An array of the last `taken` operands, with room for `total`.
    ArrayOf {
        taken: u8,
        total: u16,
        span: Span,
    },
    /// A new object that has the last operands under `keys`, which are different plain names.
    ObjectOf {
        keys: Box<[String]>,
        span: Span,
    },
    Append {
        span: Span,
    },
    /// Pushes the global object, or throws a ReferenceError when it has no `key`; a `GetProp` of `key` follows.
    CheckGlobal {
        key: String,
        span: Span,
    },
    /// Pushes the object that holds the global binding `key`: the global record's when it has one,
    /// else the global object. With `Sloppy` or `Strict` the value to store is below it and is left
    /// there for the `SetProp` that follows; `Strict` throws a ReferenceError for a name nothing has.
    /// A constant or an uninitialized binding throws. With `Loose`, which stores nothing, a missing
    /// name is not an error.
    GlobalTarget {
        key: String,
        mode: GlobalMode,
        span: Span,
    },
    /// Initializes the global lexical binding `key` with the value on top, which is popped.
    InitGlobal {
        key: String,
        span: Span,
    },
    GetProp {
        key: String,
        span: Span,
    },
    SetProp {
        key: String,
        span: Span,
    },
    GetPropDyn {
        span: Span,
    },
    ToPropertyKey {
        span: Span,
    },
    SetPropDyn {
        span: Span,
    },
    Pop {
        span: Span,
    },
    Dup {
        span: Span,
    },
    Swap {
        span: Span,
    },
    Call {
        func_index: u32,
        argc: u32,
        span: Span,
    },
    CallBuiltin {
        builtin: u16,
        argc: u32,
        span: Span,
    },
    CallMethod {
        argc: u32,
        span: Span,
    },
    New {
        func_index: u32,
        argc: u32,
        span: Span,
    },
    NewMethod {
        argc: u32,
        span: Span,
    },
    Rethrow {
        slot: u32,
        span: Span,
    },
    /// A new binding for the variable in `slot` (a loop iteration, a block
    /// entered again); closures made before keep the old one.
    RenewBinding {
        slot: u32,
        span: Span,
    },
    /// Marks the next instruction, a direct `eval`, with the block-scoped
    /// bindings visible to it. Emits no code.
    /// Makes the next property store define the property (class members).
    DefineNext {
        span: Span,
    },
    /// Pushes the running function value itself (a named function expression's
    /// own name refers to it).
    LoadCallee {
        span: Span,
    },
    EvalScope {
        aliases: Vec<(String, String)>,
        /// Names of `let`, `const` and `class` bindings of the code around.
        lexical: Vec<String>,
        /// Names the function takes from the code around it: a `var` of eval code makes its own.
        foreign: Vec<String>,
        /// Names the code around may read but not assign.
        fixed: Vec<String>,
        /// What the code around a direct `eval` allows its code (`EVAL_*`).
        flags: u8,
        span: Span,
    },
    /// Names the next call instruction by its callee source text, for
    /// "is not a function" errors. Emits no code.
    CalleeName {
        text: String,
        span: Span,
    },
    Yield {
        span: Span,
    },
    ResumeIsReturn {
        span: Span,
    },
    /// Pops a class and pushes the object `super.name` looks names up on.
    SuperBase {
        is_static: bool,
        span: Span,
    },
    YieldResult {
        span: Span,
    },
    MakeGenerator {
        span: Span,
    },
    Await {
        span: Span,
    },
    /// Throws a ReferenceError when the top value is a binding that was not initialized yet.
    CheckInit {
        span: Span,
    },
    /// Lowering only: how a lexical binding starts, settled into stores once it is known whether
    /// anything can see it before its declaration.
    Declare {
        slot: u32,
        start: Start,
        span: Span,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalMode {
    Sloppy = 0,
    Strict = 1,
    Loose = 2,
    /// An Annex B copy of a block function: it goes nowhere when the name has no `var` to take it.
    Copy = 3,
    /// The holder `delete` works on: the record's constants and lets cannot be deleted.
    Delete = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// Where the scope is entered: `uninitialized` when needed, `undefined` otherwise.
    Entry,
    /// `uninitialized` when needed, nothing otherwise.
    Uninitialized,
    /// A declaration without an initializer: `undefined`, when the binding was `uninitialized`.
    Undefined,
}


impl HirOp {
    /// Where in the source this operation comes from.
    pub fn span(&self) -> Span {
        match self {
            Self::LoadConst { span, .. } |
            Self::LoadLocal { span, .. } |
            Self::StoreLocal { span, .. } |
            Self::LoadThis { span, .. } |
            Self::BindSuperThis { span, .. } |
            Self::LoadNewTarget { span, .. } |
            Self::SetPendingNewTarget { span, .. } |
            Self::Add { span, .. } |
            Self::Concat { span, .. } |
            Self::ToNumeric { span, .. } |
            Self::Increment { span, .. } |
            Self::Negate { span, .. } |
            Self::UnaryPlus { span, .. } |
            Self::Decrement { span, .. } |
            Self::Sub { span, .. } |
            Self::Mul { span, .. } |
            Self::Div { span, .. } |
            Self::Mod { span, .. } |
            Self::Pow { span, .. } |
            Self::Lt { span, .. } |
            Self::Lte { span, .. } |
            Self::Gt { span, .. } |
            Self::Gte { span, .. } |
            Self::StrictEq { span, .. } |
            Self::StrictNotEq { span, .. } |
            Self::Eq { span, .. } |
            Self::NotEq { span, .. } |
            Self::LeftShift { span, .. } |
            Self::RightShift { span, .. } |
            Self::UnsignedRightShift { span, .. } |
            Self::BitwiseAnd { span, .. } |
            Self::BitwiseOr { span, .. } |
            Self::BitwiseXor { span, .. } |
            Self::Instanceof { span, .. } |
            Self::In { span, .. } |
            Self::Not { span, .. } |
            Self::BitwiseNot { span, .. } |
            Self::Typeof { span, .. } |
            Self::Delete { span, .. } |
            Self::NewObject { span, .. } |
            Self::NewObjectWithProto { span, .. } |
            Self::NewArray { span, .. } |
            Self::Append { span, .. } |
            Self::ArrayOf { span, .. } |
            Self::ObjectOf { span, .. } |
            Self::StepIterator { span, .. } |
            Self::CheckGlobal { span, .. } |
            Self::GetProp { span, .. } |
            Self::SetProp { span, .. } |
            Self::GetPropDyn { span, .. } |
            Self::ToPropertyKey { span, .. } |
            Self::SetPropDyn { span, .. } |
            Self::Pop { span, .. } |
            Self::Dup { span, .. } |
            Self::Swap { span, .. } |
            Self::Call { span, .. } |
            Self::CallBuiltin { span, .. } |
            Self::CallMethod { span, .. } |
            Self::New { span, .. } |
            Self::NewMethod { span, .. } |
            Self::Rethrow { span, .. } |
            Self::RenewBinding { span, .. } |
            Self::LoadCallee { span } |
            Self::DefineNext { span } |
            Self::EvalScope { span, .. } |
            Self::CalleeName { span, .. } |
            Self::Yield { span, .. } |
            Self::ResumeIsReturn { span, .. } |
            Self::SuperBase { span, .. } |
            Self::YieldResult { span, .. } |
            Self::MakeGenerator { span, .. } |
            Self::GlobalTarget { span, .. } |
            Self::InitGlobal { span, .. } |
            Self::CheckInit { span } |
            Self::Declare { span, .. } |
            Self::Await { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone)]
pub enum HirConst {
    Bool(bool),
    Int(i64),
    Float(f64),
    BigInt(String),
    Null,
    Undefined,
    String(String),
    Function(u32),
    Global(String),
    Uninit,
}

#[derive(Debug, Clone)]
pub enum HirTerminator {
    Return {
        span: Span,
    },
    Throw {
        span: Span,
    },
    Jump {
        target: HirBlockId,
    },
    Branch {
        cond: u32,
        then_block: HirBlockId,
        else_block: HirBlockId,
    },
    BranchNullish {
        cond: u32,
        then_block: HirBlockId,
        else_block: HirBlockId,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Position;

    #[test]
    fn hir_function_create() {
        let span = Span::point(Position::start());
        let func = HirFunction {
            name: Some("main".to_string()),
            given_name: None,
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
            sealed: None,
            calls_by_index: false,
        };
        assert_eq!(func.blocks.len(), 1);
    }
}
