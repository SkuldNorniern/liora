//! Straight-line code that calls script. A Temporal operation is an `async` block; every
//! observable read or conversion awaits a call the VM makes, and the block goes on with its result.
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use crate::runtime::builtins::native_call::{NativeStep, Turns};
use crate::runtime::builtins::{BuiltinContext, BuiltinError, error, native_call};
use crate::runtime::{Heap, JsStr, Value};

pub type R<T> = Result<T, Throw>;

#[derive(Debug)]
pub enum Throw {
    Type(Cow<'static, str>),
    Range(Cow<'static, str>),
    Syntax(Cow<'static, str>),
    Thrown(Value),
}

pub fn range<T>(message: &'static str) -> R<T> {
    Err(Throw::Range(Cow::Borrowed(message)))
}

pub fn type_error<T>(message: &'static str) -> R<T> {
    Err(Throw::Type(Cow::Borrowed(message)))
}

impl Throw {
    pub fn into_value(self, heap: &mut Heap) -> Value {
        match self {
            Throw::Type(message) => error::type_error(&[Value::String(JsStr::from(message.as_ref()))], heap),
            Throw::Range(message) => error::range_error(&[Value::String(JsStr::from(message.as_ref()))], heap),
            Throw::Syntax(message) => error::syntax_error(&[Value::String(JsStr::from(message.as_ref()))], heap),
            Throw::Thrown(value) => value,
        }
    }
}

struct Shared {
    heap: Cell<*mut Heap>,
    request: RefCell<Option<(Value, Value, Vec<Value>)>>,
    reply: RefCell<Option<Value>>,
    catching: Cell<bool>,
    guard: Cell<bool>,
    failure: RefCell<Option<Value>>,
    roots: RefCell<Vec<Value>>,
}

#[derive(Clone)]
pub struct Cx(Rc<Shared>);

pub type Task = Pin<Box<dyn Future<Output = R<Value>>>>;

fn is_heap_value(value: &Value) -> bool {
    !value.is_primitive()
}

impl Cx {
    /// The heap of the call that is running. Not to be held across an `await`.
    #[allow(clippy::mut_from_ref)]
    pub fn heap(&self) -> &mut Heap {
        // SAFETY: the pointer is refreshed before every poll and the borrow ends before the next await.
        unsafe { &mut *self.0.heap.get() }
    }

    pub fn keep(&self, value: &Value) {
        if is_heap_value(value) {
            self.0.roots.borrow_mut().push(value.clone());
        }
    }

    /// A call whose throw comes back as the error, for code that has to clean up after it.
    pub async fn try_call(&self, callee: Value, this: Value, args: Vec<Value>) -> Result<Value, Value> {
        self.0.catching.set(true);
        let reply = self.call(callee, this, args).await;
        self.0.catching.set(false);
        match self.0.failure.borrow_mut().take() {
            Some(thrown) => {
                self.keep(&thrown);
                Err(thrown)
            }
            None => Ok(reply),
        }
    }

    /// Runs `body` with every call it makes returning its throw as an error, so the caller can
    /// clean up before passing it on.
    pub async fn guarded<T>(&self, body: impl Future<Output = R<T>>) -> R<T> {
        self.0.guard.set(true);
        let result = body.await;
        self.0.guard.set(false);
        result
    }

    pub async fn call_r(&self, callee: Value, this: Value, args: Vec<Value>) -> R<Value> {
        if self.0.guard.get() {
            return self.try_call(callee, this, args).await.map_err(Throw::Thrown);
        }
        Ok(self.call(callee, this, args).await)
    }

    pub async fn call(&self, callee: Value, this: Value, args: Vec<Value>) -> Value {
        self.keep(&callee);
        self.keep(&this);
        args.iter().for_each(|value| self.keep(value));
        *self.0.request.borrow_mut() = Some((callee, this, args));
        Suspended(false).await;
        let reply = self.0.reply.borrow_mut().take().unwrap_or(Value::Undefined);
        self.keep(&reply);
        reply
    }

    /// `Get(object, key)`: getters, proxies and inherited accessors run.
    pub async fn get(&self, object: &Value, key: &str) -> Value {
        self.get_r(object, key).await.unwrap_or(Value::Undefined)
    }

    pub async fn get_r(&self, object: &Value, key: &str) -> R<Value> {
        if let Value::Object(id) = object {
            let heap = self.heap();
            if !heap.is_proxy_object(*id) && heap.js_accessor(*id, key).is_none() && heap.inherited_proxy(*id, key).is_none() {
                let value = heap.get_prop(*id, key);
                self.keep(&value);
                return Ok(value);
            }
        }
        let reflect = self.heap().intrinsic("Reflect");
        let get = match &reflect {
            Value::Object(id) => self.heap().get_prop(*id, "get"),
            _ => Value::Undefined,
        };
        let key = self.heap().property_key_value(key);
        let value = self.call_r(get, Value::Undefined, vec![object.clone(), key]).await?;
        Ok(value)
    }

    pub async fn to_primitive(&self, value: Value, prefer_string: Option<bool>) -> R<Value> {
        if value.is_primitive() {
            return Ok(value);
        }
        let exotic = self.get_r(&value, "Symbol.toPrimitive").await?;
        if !matches!(exotic, Value::Undefined | Value::Null) {
            if !crate::runtime::builtins::is_callable_value(&exotic, self.heap()) {
                return type_error("Symbol.toPrimitive is not a function");
            }
            let hint = match prefer_string {
                Some(true) => "string",
                Some(false) => "number",
                None => "default",
            };
            let result = self.call_r(exotic, value, vec![Value::String(JsStr::from(hint))]).await?;
            if !result.is_primitive() {
                return type_error("Cannot convert object to primitive value");
            }
            return Ok(result);
        }
        let order = if prefer_string == Some(false) { ["valueOf", "toString"] } else { ["toString", "valueOf"] };
        for name in order {
            let method = self.get_r(&value, name).await?;
            if crate::runtime::builtins::is_callable_value(&method, self.heap()) {
                let result = self.call_r(method, value.clone(), Vec::new()).await?;
                if result.is_primitive() {
                    return Ok(result);
                }
            }
        }
        type_error("Cannot convert object to primitive value")
    }

    pub async fn to_string(&self, value: Value) -> R<String> {
        let primitive = self.to_primitive(value, Some(true)).await?;
        primitive_text(&primitive)
    }

    pub async fn to_number(&self, value: Value) -> R<f64> {
        let primitive = self.to_primitive(value, Some(false)).await?;
        primitive_number(&primitive)
    }
}

pub fn primitive_text(primitive: &Value) -> R<String> {
    match primitive {
        Value::Symbol(_) => type_error("Cannot convert a Symbol value to a string"),
        Value::String(text) => Ok(text.as_str().to_string()),
        Value::Undefined => Ok("undefined".into()),
        Value::Null => Ok("null".into()),
        Value::Bool(flag) => Ok(flag.to_string()),
        Value::BigInt(digits) => Ok(digits.as_str().to_string()),
        other => Ok(crate::runtime::builtins::to_prop_key(other)),
    }
}

pub fn primitive_number(primitive: &Value) -> R<f64> {
    match primitive {
        Value::Symbol(_) => type_error("Cannot convert a Symbol value to a number"),
        Value::BigInt(_) => type_error("Cannot convert a BigInt value to a number"),
        other => Ok(crate::runtime::builtins::to_number(other)),
    }
}

struct Suspended(bool);

impl Future for Suspended {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            Poll::Pending
        }
    }
}

fn waker() -> Waker {
    fn clone(_: *const ()) -> RawWaker {
        RawWaker::new(std::ptr::null(), &VTABLE)
    }
    fn nothing(_: *const ()) {}
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, nothing, nothing, nothing);
    // SAFETY: the vtable functions ignore the data pointer.
    unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
}

struct Running {
    task: Task,
    shared: Rc<Shared>,
}

impl Running {
    fn step(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        self.shared.heap.set(heap);
        let waker = waker();
        let mut context = Context::from_waker(&waker);
        match self.task.as_mut().poll(&mut context) {
            Poll::Ready(Ok(value)) => NativeStep::Done(value),
            Poll::Ready(Err(thrown)) => NativeStep::Throw(thrown.into_value(heap)),
            Poll::Pending => {
                let (callee, this_arg, args) = self.shared.request.borrow_mut().take().expect("a pending task asks for a call");
                NativeStep::Repeat { callee, this_arg, args, then: self }
            }
        }
    }
}

impl Turns for Running {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        *self.shared.reply.borrow_mut() = Some(result);
        self.step(heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.shared.roots.borrow().iter().cloned());
        true
    }

    fn catches(&self) -> bool {
        self.shared.catching.get()
    }

    fn caught(self: Box<Self>, thrown: Value, heap: &mut Heap) -> NativeStep {
        *self.shared.failure.borrow_mut() = Some(thrown);
        *self.shared.reply.borrow_mut() = Some(Value::Undefined);
        self.step(heap)
    }
}

/// Runs `make` with the arguments; it finishes at once unless it needs script.
pub fn drive(args: &[Value], ctx: &mut BuiltinContext, make: fn(Cx, Vec<Value>) -> Task) -> Result<Value, BuiltinError> {
    let shared = Rc::new(Shared {
        heap: Cell::new(ctx.heap),
        request: RefCell::new(None),
        reply: RefCell::new(None),
        catching: Cell::new(false),
        guard: Cell::new(false),
        failure: RefCell::new(None),
        roots: RefCell::new(args.iter().filter(|value| is_heap_value(value)).cloned().collect()),
    });
    let running = Box::new(Running { task: make(Cx(shared.clone()), args.to_vec()), shared });
    native_call::run(running.step(ctx.heap), ctx.heap)
}

pub fn thrown(error: Throw, heap: &mut Heap) -> BuiltinError {
    BuiltinError::Throw(error.into_value(heap))
}
