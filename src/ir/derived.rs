//! What a derived constructor does with `this` in plain bytecode: the variable that holds it is
//! uninitialized until `super()` returns.

use super::*;

/// With `this` in `slot`: throws unless `super()` has not run yet.
pub(super) fn once(slot: u32, span: Span, ctx: &mut LowerCtx<'_>) {
    let fresh = alloc_slot(ctx);
    op(ctx, HirOp::LoadLocal { id: slot, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Uninit, span });
    op(ctx, HirOp::StrictEq { span });
    op(ctx, HirOp::StoreLocal { id: fresh, span });
    let (go, fail) = (new_block(ctx, span), new_block(ctx, span));
    set_term(ctx, HirTerminator::Branch { cond: fresh, then_block: go, else_block: fail });
    ctx.current_block = fail as usize;
    op(ctx, HirOp::LoadConst { value: HirConst::String("Super constructor may only be called once".to_string()), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Error", "ReferenceError"), argc: 1, span });
    set_term(ctx, HirTerminator::Throw { span });
    ctx.current_block = go as usize;
}

/// Pushes what the constructor gives back when its code ends or returns nothing.
pub(super) fn end(slot: u32, span: Span, ctx: &mut LowerCtx<'_>) {
    op(ctx, HirOp::LoadLocal { id: slot, span });
    op(ctx, HirOp::CheckInit { span });
}
