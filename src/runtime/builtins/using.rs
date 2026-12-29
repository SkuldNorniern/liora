//! What `using` declarations call: the functions of `disposable.js`, found by name.

use super::{BuiltinContext, BuiltinError};
use crate::runtime::{JsStr, Value};

const HELPERS: &str = "%using";

fn forward(name: &str, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Value::Object(helpers) = ctx.heap.intrinsic(HELPERS) else {
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("using declarations are not available".to_string()))], ctx.heap)));
    };
    let callee = ctx.heap.get_prop(helpers, name);
    Err(BuiltinError::Invoke { callee, this_arg: Value::Undefined, args: args.to_vec(), new_object: None })
}

pub fn open(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("open", args, ctx)
}

pub fn add(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("add", args, ctx)
}

pub fn fail(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("fail", args, ctx)
}

pub fn close(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("close", args, ctx)
}

pub fn close_async(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("closeAsync", args, ctx)
}

pub fn install(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if let Some(Value::Object(helpers)) = args.first() {
        ctx.heap.set_intrinsic(HELPERS, *helpers);
    }
    Ok(Value::Undefined)
}

#[cfg(test)]
mod tests {
    use crate::realm::probe::run;

    const RES: &str = "const log = []; const res = (n, f) => ({ [Symbol.dispose]() { log.push(n); if (f) f(); } });";

    fn logged(body: &str) -> String {
        run(&format!("{RES} {body} return log.join();")).0
    }

    #[test]
    fn disposes_in_reverse_order() {
        assert_eq!(logged("{ using a = res('a'); using b = res('b'); log.push('body'); }"), "body,b,a");
    }

    #[test]
    fn disposes_on_every_way_out() {
        assert_eq!(logged("for (let i = 0; i < 3; i++) { using a = res('a' + i); if (i == 1) break; }"), "a0,a1");
        assert_eq!(logged("for (let i = 0; i < 2; i++) { using a = res('a' + i); continue; }"), "a0,a1");
        assert_eq!(logged("(() => { using a = res('a'); return 1; })();"), "a");
        assert_eq!(logged("try { using a = res('a'); throw 1; } catch (e) { log.push('c'); }"), "a,c");
        assert_eq!(logged("l: { using a = res('a'); break l; } log.push('after');"), "a,after");
    }

    #[test]
    fn generator_return_disposes() {
        assert_eq!(logged("function* g() { using a = res('a'); yield 1; yield 2; } const it = g(); it.next(); it.return(9);"), "a");
    }

    #[test]
    fn errors_chain_through_suppressed_error() {
        let source = "try { using a = res('a', () => { throw 'da'; }); using b = res('b', () => { throw 'db'; }); throw 'body'; } catch (e) { return [e.constructor.name, e.error, e.suppressed.constructor.name, e.suppressed.error, e.suppressed.suppressed].join(); }";
        assert_eq!(run(&format!("{RES} {source}")).0, "SuppressedError,da,SuppressedError,db,body");
    }

    #[test]
    fn null_and_undefined_are_skipped() {
        assert_eq!(logged("{ using a = null; using b = undefined; using c = res('c'); }"), "c");
    }

    #[test]
    fn non_object_and_missing_method_throw() {
        assert_eq!(run("try { using a = 1; } catch (e) { return e.constructor.name; }").0, "TypeError");
        assert_eq!(run("try { using a = {}; } catch (e) { return e.constructor.name; }").0, "TypeError");
    }

    #[test]
    fn disposable_stack_runs_callbacks_in_reverse() {
        assert_eq!(logged("const s = new DisposableStack(); s.use(res('u')); s.adopt(1, (v) => log.push('ad' + v)); s.defer(() => log.push('df')); s.dispose(); log.push(s.disposed);"), "df,ad1,u,true");
    }
}
