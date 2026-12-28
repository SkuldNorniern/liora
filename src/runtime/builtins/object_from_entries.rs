//! `Object.fromEntries(iterable)`: walks the iterable like `for...of` and defines one data
//! property per entry, closing the iterator when an entry is bad or reading it throws.
use super::temporal::cx::{self, Cx, R, Task, Throw};
use super::{BuiltinContext, BuiltinError, is_callable_value, is_truthy, native_call, to_prop_key_with_heap};
use crate::runtime::heap::property_map::attr;
use crate::runtime::Value;

pub fn from_entries(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    cx::drive(args, ctx, |cx, args| -> Task { Box::pin(run(cx, args)) })
}

async fn run(cx: Cx, args: Vec<Value>) -> R<Value> {
    let iterable = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(iterable, Value::Undefined | Value::Null) {
        return cx::type_error("Object.fromEntries requires an iterable");
    }
    let target = cx.heap().alloc_object();
    cx.keep(&Value::Object(target));
    if let Some(values) = native_call::direct_values(&iterable, cx.heap()) {
        for value in &values {
            cx.keep(value);
        }
        for entry in values {
            cx.guarded(add_entry(&cx, target, entry)).await?;
        }
        return Ok(Value::Object(target));
    }
    let method = cx.get(&iterable, "Symbol.iterator").await;
    if !is_callable_value(&method, cx.heap()) {
        return cx::type_error("object is not iterable");
    }
    let iterator = cx.call(method, iterable, Vec::new()).await;
    if iterator.is_primitive() {
        return cx::type_error("iterator is not an object");
    }
    let next = cx.get(&iterator, "next").await;
    loop {
        let result = cx.call(next.clone(), iterator.clone(), Vec::new()).await;
        if result.is_primitive() {
            return cx::type_error("iterator result is not an object");
        }
        if is_truthy(&cx.get(&result, "done").await) {
            return Ok(Value::Object(target));
        }
        let entry = cx.get(&result, "value").await;
        if let Err(thrown) = cx.guarded(add_entry(&cx, target, entry)).await {
            return Err(close(&cx, &iterator, thrown).await);
        }
    }
}

async fn close(cx: &Cx, iterator: &Value, thrown: Throw) -> Throw {
    let closing = async {
        let method = cx.get_r(iterator, "return").await?;
        if is_callable_value(&method, cx.heap()) {
            cx.call_r(method, iterator.clone(), Vec::new()).await?;
        }
        Ok(())
    };
    let _ = cx.guarded(closing).await;
    thrown
}

async fn add_entry(cx: &Cx, target: usize, entry: Value) -> R<()> {
    if entry.is_primitive() {
        return cx::type_error("iterator value is not an entry object");
    }
    let key = read(cx, &entry, "0").await?;
    let value = read(cx, &entry, "1").await?;
    let primitive = cx.to_primitive(key, Some(true)).await?;
    let key = to_prop_key_with_heap(&primitive, cx.heap());
    cx.heap().define_own_data(target, &key, value, attr::DEFAULT);
    Ok(())
}

async fn read(cx: &Cx, entry: &Value, key: &str) -> R<Value> {
    if let Value::Array(id) = entry {
        let heap = cx.heap();
        if !heap.array_has_accessors(*id) {
            return Ok(crate::vm::props::resolve_get_prop(entry, key, None, heap));
        }
    }
    cx.get_r(entry, key).await
}

#[cfg(test)]
mod tests {
    use crate::host::HostHooks;
    use crate::realm::Realm;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Capture(Rc<RefCell<Vec<String>>>);

    impl HostHooks for Capture {
        fn print(&self, args: &[&str]) {
            self.0.borrow_mut().push(args.join(" "));
        }
    }

    fn run(source: &str) -> Vec<String> {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        Realm::new().run_script(&host, source).expect("script runs");
        lines.take()
    }

    #[test]
    fn reads_a_map_and_a_generator() {
        let lines = run("function* g() { yield ['x', 1]; } print(JSON.stringify(Object.fromEntries(new Map([['a', 1]]))), JSON.stringify(Object.fromEntries(g())));");
        assert_eq!(lines, [r#"{"a":1} {"x":1}"#]);
    }

    #[test]
    fn closes_the_iterator_when_an_entry_throws() {
        let lines = run("var closed = 0; var it = { [Symbol.iterator]() { return { next() { return { value: [{ toString() { throw new Error('key'); } }, 1], done: false }; }, return() { closed++; return {}; } }; } }; try { Object.fromEntries(it); } catch (e) { print(e.message, closed); } try { Object.fromEntries([1]); } catch (e) { print(e.name); }");
        assert_eq!(lines, ["key 1", "TypeError"]);
    }
}
