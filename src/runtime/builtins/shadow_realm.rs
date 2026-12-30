//! What `realm/shadow_realm.js` needs of the engine.

use super::{BuiltinContext, BuiltinError, error};
use crate::runtime::{Heap, JsStr, Value};

fn text(message: String) -> [Value; 1] {
    [Value::String(JsStr::from(message))]
}

fn realm_of(value: Option<&Value>, heap: &Heap) -> Option<u32> {
    heap.shadow_realms.get(&value?.as_object_id()?).copied()
}

/// `open(object)`: makes a realm for the object.
pub fn open(args: &[Value], heap: &mut Heap) -> Value {
    if let Some(Value::Object(id)) = args.first() {
        let number = heap.make_realm();
        heap.shadow_realms.insert(*id, number);
    }
    Value::Undefined
}

pub fn is_realm(args: &[Value], heap: &mut Heap) -> Value {
    Value::Bool(realm_of(args.first(), heap).is_some())
}

/// `keep(wrap)`: what other realms find with `wrapperOf`.
pub fn keep(args: &[Value], heap: &mut Heap) -> Value {
    heap.realm.wrap_value = args.first().cloned();
    Value::Undefined
}

/// `wrapperOf(function)`: the `wrap` of its realm, `undefined` for a revoked proxy.
pub fn wrapper_of(args: &[Value], heap: &mut Heap) -> Value {
    let realm = args.first().and_then(|function| heap.live_function_realm(function));
    realm.and_then(|realm| heap.realm_data(realm).wrap_value.clone()).unwrap_or(Value::Undefined)
}

/// `importer(object)`: the function that loads a module in its realm.
pub fn importer(_: &[Value], _: &mut Heap) -> Value {
    Value::Undefined
}

/// What was thrown in another realm, as text, without running any of its code.
fn described(thrown: &Value, heap: &Heap) -> String {
    let Value::Object(id) = thrown else {
        return match thrown {
            Value::Symbol(_) => "a symbol".to_string(),
            primitive if primitive.is_primitive() => primitive.to_string(),
            _ => "an object".to_string(),
        };
    };
    if !heap.is_error_object(*id) {
        return "an object".to_string();
    }
    let part = |key: &str| match heap.get_prop(*id, key) {
        Value::String(text) => text.to_string(),
        _ => String::new(),
    };
    match (part("name"), part("message")) {
        (name, message) if message.is_empty() => name,
        (name, message) => format!("{name}: {message}"),
    }
}

pub fn describe(args: &[Value], heap: &mut Heap) -> Value {
    let [message] = text(args.first().map(|thrown| described(thrown, heap)).unwrap_or_default());
    message
}

/// `evaluate(object, text)`: runs the text in its realm. What it throws comes back as an error of
/// this realm, a SyntaxError when the text did not parse.
pub fn evaluate(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(realm) = realm_of(args.first(), ctx.heap) else { return Ok(Value::Undefined) };
    let from = ctx.heap.enter_realm(realm);
    ctx.heap.eval_refused = false;
    let result = super::eval::eval(&args[1..], ctx);
    let refused = std::mem::take(&mut ctx.heap.eval_refused);
    ctx.heap.enter_realm(from);
    result.map_err(|failure| {
        let BuiltinError::Throw(thrown) = failure else { return failure };
        let message = described(&thrown, ctx.heap);
        BuiltinError::Throw(if refused {
            let message = message.strip_prefix("SyntaxError: ").map(str::to_string).unwrap_or(message);
            error::syntax_error(&text(message), ctx.heap)
        } else {
            error::type_error(&text(format!("The evaluated code threw: {message}")), ctx.heap)
        })
    })
}

#[cfg(test)]
mod tests {
    use crate::realm::probe::run;

    #[test]
    fn only_primitives_and_wrapped_functions_cross() {
        let out = run(
            "const r = new ShadowRealm();
            const tried = f => { try { return String(f()); } catch (e) { return e.name + (e instanceof TypeError || e instanceof SyntaxError); } };
            console.log(r.evaluate('var x = 5; x * 2'), r.evaluate('x'), typeof globalThis.x);
            const add = r.evaluate('(a, b) => a + b');
            console.log(add(1, 2), add.length, Object.getPrototypeOf(add) === Function.prototype, tried(() => new add()));
            console.log(r.evaluate('f => f(20) + 1')(n => n * 2), r.evaluate('() => () => 7')()());
            console.log(tried(() => r.evaluate('({})')), tried(() => add({}, 1)), tried(() => r.evaluate('throw 1')), tried(() => r.evaluate('...')), tried(() => r.evaluate('eval(\"...\")')));",
        );
        assert_eq!(out.0, "10 5 undefined|3 2 true TypeErrortrue|41 7|TypeErrortrue TypeErrortrue TypeErrortrue SyntaxErrortrue TypeErrortrue|undefined");
    }

    #[test]
    fn realms_have_their_own_intrinsics_and_globals() {
        let out = run(
            "const a = new ShadowRealm(), b = new ShadowRealm();
            a.evaluate('Array.prototype.last = function () { return this[this.length - 1]; }; globalThis.kept = 1;');
            console.log(a.evaluate('[1, 2].last()'), typeof [].last, b.evaluate('typeof [].last + typeof kept'));
            console.log(a.evaluate('new ShadowRealm().evaluate(\"typeof kept\")'), a.evaluate('[] instanceof Array && new Map() instanceof Map && /a/ instanceof RegExp && (() => {}) instanceof Function'));",
        );
        assert_eq!(out.0, "2 undefined undefinedundefined|undefined true|undefined");
    }
}
