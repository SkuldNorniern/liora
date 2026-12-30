//! Host abstraction for embedding. CLI and browser implement this trait.
//!
//! Engine uses host hooks for I/O and environment. Browser embedding provides
//! a different host than CLI.

use std::cell::RefCell;
use crate::runtime::builtins::native_call::{Hint, NativeStep, to_primitive};
use crate::runtime::{Heap, Value};

thread_local! {
    /// An object the last host call needed as text.
    static TEXT_WANTED: RefCell<Option<Value>> = const { RefCell::new(None) };
    static CURRENT_HOST: RefCell<Option<*const dyn HostHooks>> = RefCell::new(None);
}

/// The binding the engine gives its own `import()` request function; the
/// embedder never sees it as an ordinary host call.
pub(crate) const IMPORT_MODULE_BINDING: u32 = u32::MAX;

/// Identifies one pending `import()` so the host can complete it later with
/// [`Realm::finish_import`](crate::realm::Realm::finish_import).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportRequestId(pub u32);

/// Host callbacks. Implement for CLI (stdout) or browser (console, DOM, etc.).
pub trait HostHooks {
    /// Print values to host output. CLI writes to stdout; browser to console.
    fn print(&self, args: &[&str]);

    /// Invoke an embedding-defined function. Values belong to `heap` and may
    /// only be retained for that heap's lifetime. Errors are thrown into JS.
    /// Native work is synchronous and must enforce its own resource limits.
    fn call(&self, _binding: u32, _this: &Value, _args: &[Value], _heap: &mut Heap) -> Result<Value, Value> {
        Err(Value::String("TypeError: host function is unavailable".into()))
    }
    /// `import()` of a specifier that is not linked yet. The host starts
    /// loading it in the background and later completes the request with
    /// [`Realm::finish_import`](crate::realm::Realm::finish_import). Returning
    /// `false` rejects the import at once.
    fn import_module(&self, _specifier: &str, _referrer: &str, _request: ImportRequestId) -> bool {
        false
    }
    /// `import(specifier, { with: { type } })`: as [`HostHooks::import_module`], told the `type`
    /// import attribute (empty when there is none). A host that does not know attributes
    /// loads the module as it does without.
    fn import_module_typed(&self, specifier: &str, referrer: &str, request: ImportRequestId, _type_attribute: &str) -> bool {
        self.import_module(specifier, referrer, request)
    }
    /// What `key` is on an object of [`Heap::ask_host_for_names`] that has no such property.
    fn named(&self, _object: usize, _key: &str, _heap: &mut Heap) -> Option<Value> {
        None
    }
    /// Called while a script runs, when enough was allocated for a collection: makes it, naming
    /// the values the host holds as for [`Realm::collect`](crate::realm::Realm::collect).
    fn collect(&self, heap: &mut Heap) {
        heap.collect(&mut |_| Vec::new());
    }
}

struct HostGuard<'a> {
    cell: &'a RefCell<Option<*const dyn HostHooks>>,
    previous: Option<*const dyn HostHooks>,
}

impl Drop for HostGuard<'_> {
    fn drop(&mut self) {
        self.cell.replace(self.previous);
    }
}

/// Run closure with host active. Builtins (e.g. print) use this host.
pub fn with_host<H, R>(host: &H, f: impl FnOnce() -> R) -> R
where
    H: HostHooks + 'static,
{
    CURRENT_HOST.with(|cell| {
        let previous = cell.replace(Some(host as *const dyn HostHooks));
        let _guard = HostGuard { cell, previous };
        f()
    })
}

/// Lets the active host make a collection.
pub(crate) fn collect_via_host(heap: &mut Heap) {
    let active = CURRENT_HOST.with(|cell| *cell.borrow());
    match active {
        // SAFETY: the pointer is only set inside `with_host`; we are in that call tree.
        Some(host) => unsafe { &*host }.collect(heap),
        None => {
            heap.collect(&mut |_| Vec::new());
        }
    }
}

/// What the active host knows `key` of `object` to be.
pub(crate) fn named_via_host(object: usize, key: &str, heap: &mut Heap) -> Option<Value> {
    if heap.realm.temporal.pending && heap.realm.temporal.namespace == Some(object) {
        crate::runtime::builtins::temporal::realize(heap);
        return heap.object_has_own_property(object, key).then(|| heap.get_prop(object, key));
    }
    let active = CURRENT_HOST.with(|cell| *cell.borrow());
    // SAFETY: the pointer is only set inside `with_host`; we are in that call tree.
    active.and_then(|host| unsafe { &*host }.named(object, key, heap))
}

/// Called by builtin print. Returns true if host handled it, false for default stdout.
pub(crate) fn print_via_host(args: &[&str]) -> bool {
    CURRENT_HOST.with(|cell| {
        // Release the borrow before calling user code; a host may re-enter.
        let active = *cell.borrow();
        if let Some(ptr) = active {
            let h = unsafe {
                // SAFETY: ptr is only set inside with_host; we are in that call tree.
                &*ptr
            };
            h.print(args);
            true
        } else {
            false
        }
    })
}

/// For a host call that got an object where it needs text: converting may run
/// script, so the engine does it and makes the call again. The host returns an
/// error after this, which is used when no argument is that object.
pub fn want_text(value: &Value) {
    TEXT_WANTED.with(|wanted| *wanted.borrow_mut() = Some(value.clone()));
}

/// A host call whose object arguments become text when the host asks for it.
pub(crate) fn call_converting(binding: u32, this: Value, args: Vec<Value>, heap: &mut Heap) -> NativeStep {
    TEXT_WANTED.with(|wanted| wanted.borrow_mut().take());
    let error = match call_via_host(binding, &this, &args, heap) {
        Ok(value) => return NativeStep::Done(value),
        Err(error) => error,
    };
    let wanted = TEXT_WANTED.with(|wanted| wanted.borrow_mut().take());
    let Some(index) = wanted.and_then(|wanted| args.iter().position(|arg| *arg == wanted)) else {
        return NativeStep::Throw(error);
    };
    let value = args[index].clone();
    to_primitive(value, Hint::String, heap, Box::new(move |text, heap| {
        if matches!(text, Value::Symbol(_)) {
            return NativeStep::Throw(error);
        }
        let mut args = args;
        args[index] = Value::String(text.to_string().into());
        call_converting(binding, this, args, heap)
    }))
}

/// Runs a host setter; the assignment's value is what was assigned.
pub(crate) fn set_converting(binding: u32, target: usize, value: Value, heap: &mut Heap) -> NativeStep {
    call_converting(binding, Value::Object(target), vec![value.clone()], heap).with_result(value)
}

pub(crate) fn call_via_host(binding: u32, this: &Value, args: &[Value], heap: &mut Heap) -> Result<Value, Value> {
    CURRENT_HOST.with(|cell| {
        let active = *cell.borrow();
        match active {
            Some(ptr) if binding == IMPORT_MODULE_BINDING => {
                // SAFETY: as below.
                let host = unsafe { &*ptr };
                let text = |index: usize| match args.get(index) {
                    Some(Value::String(s)) => s.to_string(),
                    _ => String::new().into(),
                };
                let id = match args.get(2) {
                    Some(Value::Int(n)) => *n as u32,
                    Some(Value::Number(n)) => *n as u32,
                    _ => 0,
                };
                Ok(Value::Bool(host.import_module_typed(&text(0), &text(1), ImportRequestId(id), &text(3))))
            }
            Some(ptr) => {
                // SAFETY: with_host keeps the host alive throughout this call;
                // no RefCell borrow is held across embedding code.
                unsafe { (&*ptr).call(binding, this, args, heap) }
            }
            None => Err(Value::String("TypeError: host function is unavailable".into())),
        }
    })
}

/// CLI host: print to stdout.
pub struct CliHost;

impl HostHooks for CliHost {
    fn print(&self, args: &[&str]) {
        use std::io::Write;
        let mut out = std::io::stdout();
        for (i, s) in args.iter().enumerate() {
            if i > 0 {
                let _ = write!(out, " ");
            }
            let _ = write!(out, "{}", s);
        }
        let _ = writeln!(out);
        let _ = out.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct TestHost(Rc<RefCell<Vec<String>>>);

    impl HostHooks for TestHost {
        fn print(&self, args: &[&str]) {
            for s in args {
                self.0.borrow_mut().push((*s).to_string());
            }
        }
    }

    #[test]
    fn native_callbacks_restore_nested_hosts_and_require_an_active_scope() {
        struct Native(u32);
        impl HostHooks for Native {
            fn print(&self, _: &[&str]) {}
            fn call(&self, binding: u32, _: &Value, _: &[Value], heap: &mut Heap) -> Result<Value, Value> {
                assert_eq!(binding, self.0);
                if binding == 1 {
                    with_host(&Native(2), || {
                        assert_eq!(call_via_host(2, &Value::Null, &[], heap), Ok(Value::Int(2)));
                    });
                }
                Ok(Value::Int(binding as i32))
            }
        }
        let mut heap = Heap::new();
        assert!(call_via_host(1, &Value::Null, &[], &mut heap).is_err());
        with_host(&Native(1), || {
            assert_eq!(call_via_host(1, &Value::Null, &[], &mut heap), Ok(Value::Int(1)));
            assert_eq!(call_via_host(1, &Value::Null, &[], &mut heap), Ok(Value::Int(1)));
        });
        assert!(call_via_host(1, &Value::Null, &[], &mut heap).is_err());
    }

    #[test]
    fn panicking_nested_host_restores_the_previous_binding() {
        let outer_lines = Rc::new(RefCell::new(Vec::new()));
        let outer = TestHost(outer_lines.clone());
        with_host(&outer, || {
            let inner = TestHost(Rc::new(RefCell::new(Vec::new())));
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_host(&inner, || panic!("host unwound"));
            }));
            assert!(result.is_err());
            assert!(print_via_host(&["outer"]));
        });
        assert_eq!(*outer_lines.borrow(), ["outer"]);
        CURRENT_HOST.with(|cell| assert!(cell.borrow().is_none()));
    }

    #[test]
    fn host_callbacks_can_reenter_with_another_host() {
        struct Nested(TestHost);
        impl HostHooks for Nested {
            fn print(&self, args: &[&str]) {
                with_host(&self.0, || { assert!(print_via_host(args)); });
            }
        }
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Nested(TestHost(lines.clone()));
        with_host(&host, || { assert!(print_via_host(&["nested"])); });
        assert_eq!(*lines.borrow(), ["nested"]);
        CURRENT_HOST.with(|cell| assert!(cell.borrow().is_none()));
    }

    #[test]
    fn with_host_custom_print() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = TestHost(captured.clone());
        with_host(&host, || {
            print_via_host(&["hello", "42"]);
        });
        let v = captured.borrow();
        assert_eq!(v.as_slice(), &["hello", "42"]);
    }
}
