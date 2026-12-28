//! `yield*`: the delegation loop of a generator or async generator.

use super::*;

/// The iterable is on the stack; the value of the `yield*` is left there.
pub(super) fn compile_yield_delegate(span: Span, ctx: &mut LowerCtx<'_>) {
    let is_async = ctx.async_generator;
    let iter = alloc_slot(ctx);
    let next_fn = alloc_slot(ctx);
    let sync = alloc_slot(ctx);
    let received = alloc_slot(ctx);
    let mode = alloc_slot(ctx);
    let thrown = alloc_slot(ctx);
    let result = alloc_slot(ctx);
    let done = alloc_slot(ctx);
    let value = alloc_slot(ctx);
    let method = alloc_slot(ctx);
    let flag = alloc_slot(ctx);
    let caught = alloc_slot(ctx);
    let swallowed = alloc_slot(ctx);

    if is_async {
        let pair = alloc_slot(ctx);
        op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "getAsyncDelegate"), argc: 1, span });
        op(ctx, HirOp::StoreLocal { id: pair, span });
        op(ctx, HirOp::LoadLocal { id: pair, span });
        op(ctx, HirOp::GetProp { key: "0".to_string(), span });
        op(ctx, HirOp::StoreLocal { id: iter, span });
        op(ctx, HirOp::LoadLocal { id: pair, span });
        op(ctx, HirOp::GetProp { key: "1".to_string(), span });
        op(ctx, HirOp::StoreLocal { id: sync, span });
    } else {
        op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "getIterator"), argc: 1, span });
        op(ctx, HirOp::StoreLocal { id: iter, span });
    }
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::GetProp { key: "next".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: next_fn, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
    op(ctx, HirOp::StoreLocal { id: received, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(0), span });
    op(ctx, HirOp::StoreLocal { id: mode, span });

    let loop_head = new_block(ctx, span);
    let is_throw = new_block(ctx, span);
    let not_throw = new_block(ctx, span);
    let throw_block = new_block(ctx, span);
    let return_block = new_block(ctx, span);
    let next_block = new_block(ctx, span);
    let got_result = new_block(ctx, span);
    let have_parts = new_block(ctx, span);
    let finished = new_block(ctx, span);
    let finished_return = new_block(ctx, span);
    let finished_value = new_block(ctx, span);
    let after = new_block(ctx, span);

    set_term(ctx, HirTerminator::Jump { target: loop_head });
    ctx.current_block = loop_head as usize;
    branch_on_mode(ctx, mode, 1, flag, is_throw, not_throw, span);
    ctx.current_block = is_throw as usize;
    set_term(ctx, HirTerminator::Jump { target: throw_block });
    ctx.current_block = not_throw as usize;
    branch_on_mode(ctx, mode, 2, flag, return_block, next_block, span);

    ctx.current_block = next_block as usize;
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::LoadLocal { id: next_fn, span });
    op(ctx, HirOp::LoadLocal { id: received, span });
    op(ctx, HirOp::CallMethod { argc: 1, span });
    op(ctx, HirOp::StoreLocal { id: result, span });
    set_term(ctx, HirTerminator::Jump { target: got_result });

    ctx.current_block = throw_block as usize;
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::GetProp { key: "throw".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: method, span });
    let call_throw = new_block(ctx, span);
    let no_throw = new_block(ctx, span);
    set_term(ctx, HirTerminator::BranchNullish { cond: method, then_block: no_throw, else_block: call_throw });

    ctx.current_block = call_throw as usize;
    call_with_received(ctx, iter, method, thrown, span);
    op(ctx, HirOp::StoreLocal { id: result, span });
    set_term(ctx, HirTerminator::Jump { target: got_result });

    ctx.current_block = no_throw as usize;
    let closed = if is_async {
        let sync_close = new_block(ctx, span);
        let async_close = new_block(ctx, span);
        set_term(ctx, HirTerminator::Branch { cond: sync, then_block: sync_close, else_block: async_close });
        let sync_end = emit_iterator_close(ctx, iter, false, span, sync_close);
        let async_end = emit_iterator_close(ctx, iter, true, span, async_close);
        let joined = new_block(ctx, span);
        ctx.current_block = sync_end as usize;
        set_term(ctx, HirTerminator::Jump { target: joined });
        ctx.current_block = async_end as usize;
        set_term(ctx, HirTerminator::Jump { target: joined });
        joined
    } else {
        emit_iterator_close(ctx, iter, false, span, no_throw)
    };
    ctx.current_block = closed as usize;
    op(ctx, HirOp::LoadConst { value: HirConst::String("The iterator does not provide a 'throw' method".to_string()), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Error", "TypeError"), argc: 1, span });
    set_term(ctx, HirTerminator::Throw { span });

    ctx.current_block = return_block as usize;
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::GetProp { key: "return".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: method, span });
    let call_return = new_block(ctx, span);
    let no_return = new_block(ctx, span);
    set_term(ctx, HirTerminator::BranchNullish { cond: method, then_block: no_return, else_block: call_return });

    ctx.current_block = call_return as usize;
    call_with_received(ctx, iter, method, received, span);
    op(ctx, HirOp::StoreLocal { id: result, span });
    set_term(ctx, HirTerminator::Jump { target: got_result });

    ctx.current_block = no_return as usize;
    if is_async {
        let waits = new_block(ctx, span);
        let returns = new_block(ctx, span);
        set_term(ctx, HirTerminator::Branch { cond: sync, then_block: returns, else_block: waits });
        ctx.current_block = waits as usize;
        op(ctx, HirOp::LoadLocal { id: received, span });
        op(ctx, HirOp::Await { span });
        op(ctx, HirOp::StoreLocal { id: received, span });
        set_term(ctx, HirTerminator::Jump { target: returns });
        ctx.current_block = returns as usize;
    }
    op(ctx, HirOp::LoadLocal { id: received, span });
    op(ctx, HirOp::StoreLocal { id: value, span });
    set_term(ctx, HirTerminator::Jump { target: finished_return });

    ctx.current_block = got_result as usize;
    if is_async {
        let from_sync = new_block(ctx, span);
        let from_async = new_block(ctx, span);
        set_term(ctx, HirTerminator::Branch { cond: sync, then_block: from_sync, else_block: from_async });

        ctx.current_block = from_async as usize;
        op(ctx, HirOp::LoadLocal { id: result, span });
        op(ctx, HirOp::Await { span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "checkResult"), argc: 1, span });
        op(ctx, HirOp::StoreLocal { id: result, span });
        read_done_and_value(ctx, result, done, value, span);
        set_term(ctx, HirTerminator::Jump { target: have_parts });

        ctx.current_block = from_sync as usize;
        op(ctx, HirOp::LoadLocal { id: result, span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "checkResult"), argc: 1, span });
        op(ctx, HirOp::StoreLocal { id: result, span });
        read_done_and_value(ctx, result, done, value, span);

        // The value of a sync iterator's result is awaited here; if that rejects and the
        // iterator is not finished, the iterator is closed first.
        let wait = new_block(ctx, span);
        let wait_failed = new_block(ctx, span);
        set_term(ctx, HirTerminator::Jump { target: wait });
        ctx.current_block = wait as usize;
        op(ctx, HirOp::LoadLocal { id: value, span });
        op(ctx, HirOp::Await { span });
        op(ctx, HirOp::StoreLocal { id: value, span });
        set_term(ctx, HirTerminator::Jump { target: have_parts });
        ctx.exception_regions.push(ExceptionRegion {
            try_entry_block: wait,
            handler_block: wait_failed,
            catch_slot: caught,
            is_finally: false,
        });

        ctx.current_block = wait_failed as usize;
        let rethrow = new_block(ctx, span);
        let close_first = new_block(ctx, span);
        let maybe_close = new_block(ctx, span);
        op(ctx, HirOp::LoadLocal { id: done, span });
        op(ctx, HirOp::StoreLocal { id: flag, span });
        set_term(ctx, HirTerminator::Branch { cond: flag, then_block: rethrow, else_block: maybe_close });
        ctx.current_block = maybe_close as usize;
        branch_on_mode(ctx, mode, 2, flag, rethrow, close_first, span);

        ctx.current_block = close_first as usize;
        let attempt = new_block(ctx, span);
        let attempt_call = new_block(ctx, span);
        let attempt_failed = new_block(ctx, span);
        set_term(ctx, HirTerminator::Jump { target: attempt });
        ctx.current_block = attempt as usize;
        op(ctx, HirOp::LoadLocal { id: iter, span });
        op(ctx, HirOp::GetProp { key: "return".to_string(), span });
        op(ctx, HirOp::StoreLocal { id: method, span });
        set_term(ctx, HirTerminator::BranchNullish { cond: method, then_block: rethrow, else_block: attempt_call });
        ctx.current_block = attempt_call as usize;
        op(ctx, HirOp::LoadLocal { id: iter, span });
        op(ctx, HirOp::LoadLocal { id: method, span });
        op(ctx, HirOp::CallMethod { argc: 0, span });
        op(ctx, HirOp::Pop { span });
        set_term(ctx, HirTerminator::Jump { target: rethrow });
        ctx.exception_regions.push(ExceptionRegion {
            try_entry_block: attempt,
            handler_block: attempt_failed,
            catch_slot: swallowed,
            is_finally: false,
        });
        ctx.current_block = attempt_failed as usize;
        set_term(ctx, HirTerminator::Jump { target: rethrow });

        ctx.current_block = rethrow as usize;
        op(ctx, HirOp::LoadLocal { id: caught, span });
        set_term(ctx, HirTerminator::Throw { span });
    } else {
        op(ctx, HirOp::LoadLocal { id: result, span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "checkResult"), argc: 1, span });
        op(ctx, HirOp::StoreLocal { id: result, span });
        op(ctx, HirOp::LoadLocal { id: result, span });
        op(ctx, HirOp::GetProp { key: "done".to_string(), span });
        op(ctx, HirOp::StoreLocal { id: done, span });
        let read_value = new_block(ctx, span);
        set_term(ctx, HirTerminator::Branch { cond: done, then_block: read_value, else_block: have_parts });
        ctx.current_block = read_value as usize;
        op(ctx, HirOp::LoadLocal { id: result, span });
        op(ctx, HirOp::GetProp { key: "value".to_string(), span });
        op(ctx, HirOp::StoreLocal { id: value, span });
        set_term(ctx, HirTerminator::Jump { target: have_parts });
    }

    ctx.current_block = have_parts as usize;
    let yield_block = new_block(ctx, span);
    let resume_return = new_block(ctx, span);
    let handler = new_block(ctx, span);
    let resumed = new_block(ctx, span);
    set_term(ctx, HirTerminator::Branch { cond: done, then_block: finished, else_block: yield_block });

    ctx.current_block = yield_block as usize;
    if is_async {
        op(ctx, HirOp::LoadLocal { id: value, span });
    } else {
        op(ctx, HirOp::YieldResult { span });
        op(ctx, HirOp::LoadLocal { id: result, span });
    }
    op(ctx, HirOp::Yield { span });
    op(ctx, HirOp::StoreLocal { id: received, span });
    op(ctx, HirOp::ResumeIsReturn { span });
    op(ctx, HirOp::StoreLocal { id: flag, span });
    set_term(ctx, HirTerminator::Branch { cond: flag, then_block: resume_return, else_block: resumed });

    ctx.current_block = resume_return as usize;
    if is_async {
        op(ctx, HirOp::LoadLocal { id: received, span });
        op(ctx, HirOp::Await { span });
        op(ctx, HirOp::StoreLocal { id: received, span });
    }
    op(ctx, HirOp::LoadConst { value: HirConst::Int(2), span });
    op(ctx, HirOp::StoreLocal { id: mode, span });
    set_term(ctx, HirTerminator::Jump { target: loop_head });
    ctx.exception_regions.push(ExceptionRegion {
        try_entry_block: yield_block,
        handler_block: handler,
        catch_slot: thrown,
        is_finally: false,
    });

    ctx.current_block = handler as usize;
    op(ctx, HirOp::LoadConst { value: HirConst::Int(1), span });
    op(ctx, HirOp::StoreLocal { id: mode, span });
    set_term(ctx, HirTerminator::Jump { target: loop_head });

    ctx.current_block = resumed as usize;
    op(ctx, HirOp::LoadConst { value: HirConst::Int(0), span });
    op(ctx, HirOp::StoreLocal { id: mode, span });
    set_term(ctx, HirTerminator::Jump { target: loop_head });

    ctx.current_block = finished as usize;
    branch_on_mode(ctx, mode, 2, flag, finished_return, finished_value, span);

    ctx.current_block = finished_value as usize;
    op(ctx, HirOp::LoadLocal { id: value, span });
    set_term(ctx, HirTerminator::Jump { target: after });

    ctx.current_block = finished_return as usize;
    op(ctx, HirOp::LoadLocal { id: value, span });
    if ctx.finally_frames.is_empty() {
        set_term(ctx, HirTerminator::Return { span });
    } else {
        let slot = finally_return_slot(ctx);
        op(ctx, HirOp::StoreLocal { id: slot, span });
        route_through_finally(ctx, ExitKind::Return, 0, 0, span);
    }

    ctx.current_block = after as usize;
}

fn branch_on_mode(
    ctx: &mut LowerCtx<'_>,
    mode: u32,
    wanted: i64,
    flag: u32,
    then_block: HirBlockId,
    else_block: HirBlockId,
    span: Span,
) {
    op(ctx, HirOp::LoadLocal { id: mode, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(wanted), span });
    op(ctx, HirOp::StrictEq { span });
    op(ctx, HirOp::StoreLocal { id: flag, span });
    set_term(ctx, HirTerminator::Branch { cond: flag, then_block, else_block });
}

fn call_with_received(ctx: &mut LowerCtx<'_>, iter: u32, method: u32, argument: u32, span: Span) {
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::LoadLocal { id: method, span });
    op(ctx, HirOp::LoadLocal { id: argument, span });
    op(ctx, HirOp::CallMethod { argc: 1, span });
}

fn read_done_and_value(ctx: &mut LowerCtx<'_>, result: u32, done: u32, value: u32, span: Span) {
    op(ctx, HirOp::LoadLocal { id: result, span });
    op(ctx, HirOp::GetProp { key: "done".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: done, span });
    op(ctx, HirOp::LoadLocal { id: result, span });
    op(ctx, HirOp::GetProp { key: "value".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: value, span });
}

#[cfg(test)]
mod tests {
    fn printed(script: &str) -> Vec<String> {
        crate::realm::printed_by(script)
    }

    #[test]
    fn return_runs_the_inner_finally_and_comes_back_as_the_result() {
        let out = printed(
            "var log = []; function* inner() { try { yield 1; yield 2; } finally { log.push('fin'); } } function* outer() { return yield* inner(); } var g = outer(); g.next(); print(JSON.stringify(g.return(7)), log.pop());",
        );
        assert_eq!(out, ["{\"value\":7,\"done\":true} fin"]);
    }

    #[test]
    fn sync_delegation_passes_the_inner_result_object_on() {
        let out = printed(
            "var raw = { done: false, value: 5 }; var it = { [Symbol.iterator]() { return { next() { return raw; } }; } }; function* d() { yield* it; } print(d().next() === raw);",
        );
        assert_eq!(out, ["true"]);
    }

    #[test]
    fn iterator_methods_behind_getters_are_called() {
        let out = printed(
            "var o = { get [Symbol.iterator]() { return function* () { yield 9; }; } }; print([...(function* () { yield* o; })()].join());",
        );
        assert_eq!(out, ["9"]);
    }

    #[test]
    fn async_delegation_awaits_values_of_sync_iterators() {
        let out = printed(
            "var it = { [Symbol.iterator]() { return { next() { return { value: Promise.resolve(1), done: false }; } }; } }; async function* g() { yield* it; } g().next().then(function (r) { print(typeof r.value); });",
        );
        assert_eq!(out, ["number"]);
    }
}
