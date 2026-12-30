use crate::runtime::JsStr;
use super::Heap;
use crate::runtime::{GeneratorState, Job, PromiseRecord, PromiseState, Reaction, Value};

impl Heap {
    pub fn alloc_generator(&mut self, state: GeneratorState) -> usize {
        self.charge(Self::GENERATOR_BYTES + (state.locals.len() + state.operand_stack.len()) * Self::ELEMENT_BYTES);
        super::place(&mut self.generator_states, &mut self.free.generators, state)
    }

    pub fn get_generator(&self, id: usize) -> Option<&GeneratorState> {
        self.generator_states.get(id)
    }

    pub fn get_generator_mut(&mut self, id: usize) -> Option<&mut GeneratorState> {
        self.generator_states.get_mut(id)
    }

    /// A new promise; a settled `state` counts as already resolved.
    pub fn alloc_promise(&mut self, state: PromiseState) -> usize {
        self.charge(Self::PROMISE_BYTES);
        let resolved = !matches!(state, PromiseState::Pending);
        let rejected = if let PromiseState::Rejected(reason) = &state { Some(reason.clone()) } else { None };
        let record = PromiseRecord { state, fulfill_reactions: Vec::new(), reject_reactions: Vec::new(), resolved, handled: false };
        let id = super::place(&mut self.promises, &mut self.free.promises, record);
        self.note_home(4, id);
        if let Some(reason) = rejected {
            // Rejected at creation with no handler yet.
            self.rejection_events.push(crate::runtime::RejectionEvent::Unhandled {
                promise: crate::runtime::Value::Promise(id),
                reason,
            });
        }
        id
    }

    pub fn get_promise(&self, id: usize) -> Option<&PromiseRecord> {
        self.promises.get(id)
    }

    pub fn get_promise_mut(&mut self, id: usize) -> Option<&mut PromiseRecord> {
        self.promises.get_mut(id)
    }

    /// Queues `callback` to run at the next microtask checkpoint, after the
    /// jobs already waiting (the host's `queueMicrotask`).
    pub fn enqueue_microtask(&mut self, callback: Value) {
        self.jobs.push_back(Job::Callback { callback });
    }

    pub fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn next_job(&mut self) -> Option<Job> {
        if self.agent.is_some() && self.has_async_waiters() {
            self.pump_waiters(std::time::Duration::ZERO);
        }
        self.jobs.pop_front()
    }

    /// The `then` of a value when it is a thenable: the callable `then` an object-like value has.
    /// A getter is not run here; `resolve` functions that meet one run it themselves.
    fn then_of(&mut self, value: &Value) -> Option<Value> {
        if !crate::runtime::builtins::native_call::is_object(value) {
            return None;
        }
        let then = crate::vm::props::resolve_get_prop(value, "then", None, self);
        crate::runtime::builtins::is_callable_value(&then, self).then_some(then)
    }

    /// The promise resolve functions: they work once per promise. A
    /// thenable is adopted in a job; anything else fulfills.
    pub fn resolve_promise(&mut self, id: usize, value: Value) {
        let Some(record) = self.promises.get_mut(id) else { return };
        if record.resolved {
            return;
        }
        record.resolved = true;
        if value == Value::Promise(id) {
            let error = crate::runtime::builtins::error::type_error(
                &[Value::String(JsStr::from("Chaining cycle detected for promise".to_string()))],
                self,
            );
            self.settle(id, PromiseState::Rejected(error));
            return;
        }
        if let Some((callee, args)) = self.script_read_of_then(&value) {
            self.jobs.push_back(Job::ReadThen { promise: id, thenable: value, callee, args });
            return;
        }
        let then = self.then_of(&value);
        self.resolve_with_then(id, value, then);
    }

    /// Resolves a promise whose `resolved` flag is set already, given the `then` the value has.
    pub fn resolve_with_then(&mut self, id: usize, value: Value, then: Option<Value>) {
        match then {
            Some(then) => self.jobs.push_back(Job::ResolveThenable { promise: id, thenable: value, then }),
            None => self.settle(id, PromiseState::Fulfilled(value)),
        }
    }

    /// The call that does `Get(value, "then")` when that has to run script: a getter or a proxy trap.
    fn script_read_of_then(&mut self, value: &Value) -> Option<(Value, Vec<Value>)> {
        use crate::runtime::builtins::native_call::{getter_of, is_object, proxy_get};
        if !is_object(value) {
            return None;
        }
        proxy_get(value, "then", self).or_else(|| getter_of(value, "then", self).map(|getter| (getter, Vec::new())))
    }

    /// The promise reject functions.
    pub fn reject_promise(&mut self, id: usize, reason: Value) {
        let Some(record) = self.promises.get_mut(id) else { return };
        if record.resolved {
            return;
        }
        record.resolved = true;
        self.settle(id, PromiseState::Rejected(reason));
    }

    /// Settles a pending promise and queues its reactions.
    pub fn settle(&mut self, id: usize, state: PromiseState) {
        let Some(record) = self.promises.get_mut(id) else { return };
        if !matches!(record.state, PromiseState::Pending) {
            return;
        }
        let fulfill = std::mem::take(&mut record.fulfill_reactions);
        let reject = std::mem::take(&mut record.reject_reactions);
        if let PromiseState::Rejected(reason) = &state
            && !record.handled
        {
            self.rejection_events.push(crate::runtime::RejectionEvent::Unhandled {
                promise: crate::runtime::Value::Promise(id),
                reason: reason.clone(),
            });
        }
        let (reactions, argument) = match &state {
            PromiseState::Fulfilled(value) => (fulfill, value.clone()),
            PromiseState::Rejected(reason) => (reject, reason.clone()),
            PromiseState::Pending => return,
        };
        record.state = state;
        for reaction in reactions {
            self.jobs.push_back(Job::Reaction { reaction, argument: argument.clone() });
        }
    }

    /// `PerformPromiseThen`: runs the reactions when `id` settles (queued at
    /// once when it already has).
    pub fn subscribe(&mut self, id: usize, on_fulfilled: Reaction, on_rejected: Reaction) {
        let Some(record) = self.promises.get_mut(id) else { return };
        let was_handled = std::mem::replace(&mut record.handled, true);
        match record.state.clone() {
            PromiseState::Pending => {
                record.fulfill_reactions.push(on_fulfilled);
                record.reject_reactions.push(on_rejected);
            }
            PromiseState::Fulfilled(value) => self.jobs.push_back(Job::Reaction { reaction: on_fulfilled, argument: value }),
            PromiseState::Rejected(reason) => {
                if !was_handled {
                    self.rejection_events.push(crate::runtime::RejectionEvent::Handled {
                        promise: crate::runtime::Value::Promise(id),
                    });
                }
                self.jobs.push_back(Job::Reaction { reaction: on_rejected, argument: reason });
            }
        }
    }

    /// The rejection events since the last call, for the host.
    pub fn take_rejection_events(&mut self) -> Vec<crate::runtime::RejectionEvent> {
        std::mem::take(&mut self.rejection_events)
    }

    /// `PromiseResolve(%Promise%, value)`: a promise stays itself; anything
    /// else gets a new promise resolved with it.
    pub fn promise_resolve(&mut self, value: Value) -> usize {
        if let Value::Promise(id) = value {
            return id;
        }
        let id = self.alloc_promise(PromiseState::Pending);
        self.resolve_promise(id, value);
        id
    }
}
