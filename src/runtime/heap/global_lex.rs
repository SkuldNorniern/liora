//! The global declarative record: the `let`, `const` and `class` bindings of a realm's scripts,
//! kept beside the global object and shadowing its properties.

use super::property_map::attr;
use crate::fast_hash::HashSet;
use crate::runtime::{Heap, JsStr, Value};

#[derive(Default)]
pub(crate) struct GlobalLex {
    /// An object without prototype that holds the bindings as properties, so that reads and writes
    /// go through the same caches as the global object's. A `const` is not writable; one not yet
    /// initialized holds `Value::Uninit`.
    pub(crate) object: Option<usize>,
    /// The names `var` and function declarations made on the global object.
    pub(crate) var_names: HashSet<String>,
}

/// What one script declares at its top level.
#[derive(Default)]
pub struct ScriptDeclarations {
    pub lexical: Vec<(String, bool)>,
    pub vars: Vec<String>,
    pub functions: Vec<String>,
    /// The functions in blocks that Annex B gives a `var` of their name where that is possible.
    pub annex_b: Vec<String>,
}

pub enum DeclareError {
    Syntax(String),
    Type(String),
}

/// What the lexical record says of a name.
pub(crate) enum Lex {
    Absent,
    Uninit,
    Bound { writable: bool, value: Value },
}

impl Heap {
    pub(crate) fn lex_object(&self) -> Option<usize> {
        self.realm.global_lex.object
    }

    #[inline(always)]
    pub(crate) fn lex_lookup(&self, name: &JsStr) -> Lex {
        let Some(id) = self.realm.global_lex.object else { return Lex::Absent };
        let Some(object) = self.objects.get(id) else { return Lex::Absent };
        if let Some(found) = self.lex_known(id, name) {
            return found;
        }
        let _ = self.learn_read(&Value::Object(id), name);
        if let Some(found) = self.lex_known(id, name) {
            return found;
        }
        match object.props.find(name) {
            Some((at, attrs)) => match object.props.at(at) {
                Some(Value::Uninit) => Lex::Uninit,
                Some(value) => Lex::Bound { writable: attrs & attr::WRITABLE != 0, value: value.clone() },
                None => Lex::Absent,
            },
            None => Lex::Absent,
        }
    }

    /// A global's value through the caches: the record's first. `None` when only a slower look can
    /// tell, such as for an uninitialized binding.
    #[inline(always)]
    pub(crate) fn quick_global(&self, name: &JsStr) -> Option<Value> {
        if self.realm.global_lex.object.is_some() {
            match self.lex_lookup(name) {
                Lex::Absent => {}
                Lex::Bound { value, .. } => return Some(value),
                Lex::Uninit => return None,
            }
        }
        self.quick_read(&Value::Object(self.global_object()), name)
    }

    pub(crate) fn lexical_value(&self, name: &str) -> Option<Value> {
        let id = self.realm.global_lex.object?;
        self.objects.get(id)?.props.get(name).cloned()
    }

    pub(crate) fn has_lexical_binding(&self, name: &str) -> bool {
        self.realm.global_lex.object.is_some_and(|id| self.object_has_own_property(id, name))
    }

    /// Sets a binding the declaration instantiation made.
    pub(crate) fn initialize_lexical(&mut self, name: &str, value: Value) {
        let Some(id) = self.realm.global_lex.object else { return };
        let attrs = self.own_property_attrs(id, name).unwrap_or(attr::WRITABLE | attr::ENUMERABLE);
        self.define_own_data(id, name, value, attrs);
    }

    /// The object a store to the global `name` goes to, or the error of the store.
    pub(crate) fn global_target(&mut self, name: &JsStr, mode: u8) -> Result<Value, (&'static str, String)> {
        let global = self.global_object();
        if mode == 4 {
            if self.has_lexical_binding(name) {
                return Ok(Value::Object(self.realm.global_lex.object.unwrap_or(global)));
            }
            if self.own_property_attrs(global, name).is_some_and(|attrs| attrs & attr::CONFIGURABLE != 0) {
                self.realm.global_lex.var_names.remove(&**name);
            }
            return Ok(Value::Object(global));
        }
        match self.lex_lookup(name) {
            Lex::Uninit if mode == 3 => Ok(Value::Object(self.alloc_object())),
            Lex::Uninit => Err(("ReferenceError", format!("Cannot access '{name}' before initialization"))),
            Lex::Bound { .. } if mode == 3 => Ok(Value::Object(self.alloc_object())),
            Lex::Bound { writable: false, .. } if mode != 2 => Err(("TypeError", "Assignment to constant variable.".to_string())),
            Lex::Bound { .. } => Ok(Value::Object(self.realm.global_lex.object.unwrap_or(global))),
            Lex::Absent if mode == 3 && !self.can_declare_global_var(name) => Ok(Value::Object(self.alloc_object())),
            Lex::Absent if mode == 1 && !self.object_has_property(global, name) && (!self.is_host_named(global, name) || crate::host::named_via_host(global, name, self).is_none()) => {
                Err(("ReferenceError", format!("{name} is not defined")))
            }
            Lex::Absent => Ok(Value::Object(global)),
        }
    }

    /// The attributes the standard gives the properties of the global object: its values are fixed,
    /// the rest can be replaced and deleted but are not listed.
    pub(super) fn harden_globals(&mut self) {
        let global = self.global_object();
        self.define_own_data(global, "undefined", Value::Undefined, 0);
        for key in self.own_keys(global) {
            let attrs = if matches!(key.as_str(), "NaN" | "Infinity" | "undefined") { 0 } else { attr::HIDDEN };
            self.set_own_property_attrs(global, &key, attrs);
        }
    }

    fn restricted_global_property(&self, name: &str) -> bool {
        let global = self.global_object();
        self.own_property_attrs(global, name).is_some_and(|attrs| attrs & attr::CONFIGURABLE == 0)
    }

    fn can_declare_global_function(&self, name: &str) -> bool {
        let global = self.global_object();
        match self.own_property_attrs(global, name) {
            None => self.is_extensible(global),
            Some(attrs) => attrs & attr::CONFIGURABLE != 0 || attrs & (attr::WRITABLE | attr::ENUMERABLE) == attr::WRITABLE | attr::ENUMERABLE,
        }
    }

    fn can_declare_global_var(&self, name: &str) -> bool {
        let global = self.global_object();
        self.object_has_own_property(global, name) || self.is_extensible(global)
    }

    /// GlobalDeclarationInstantiation: checks every name a script declares against the global
    /// object and the record, then creates the bindings.
    pub fn declare_script(&mut self, declared: &ScriptDeclarations, deletable: bool) -> Result<(), DeclareError> {
        let configurable = if deletable { attr::CONFIGURABLE } else { 0 };
        let global = self.global_object();
        for (name, _) in &declared.lexical {
            if self.realm.global_lex.var_names.contains(name) || self.has_lexical_binding(name) || self.restricted_global_property(name) {
                return Err(DeclareError::Syntax(format!("Identifier '{name}' has already been declared")));
            }
        }
        for name in declared.vars.iter().chain(&declared.functions) {
            if self.has_lexical_binding(name) {
                return Err(DeclareError::Syntax(format!("Identifier '{name}' has already been declared")));
            }
        }
        for name in &declared.functions {
            if !self.can_declare_global_function(name) {
                return Err(DeclareError::Type(format!("Cannot declare global function '{name}'")));
            }
        }
        for name in &declared.vars {
            if !self.can_declare_global_var(name) {
                return Err(DeclareError::Type(format!("Cannot declare global variable '{name}'")));
            }
        }
        if !declared.lexical.is_empty() {
            let lex = match self.realm.global_lex.object {
                Some(id) => id,
                None => {
                    let id = self.alloc_bare_object();
                    self.realm.global_lex.object = Some(id);
                    self.chain_epoch += 1;
                    id
                }
            };
            for (name, constant) in &declared.lexical {
                let attrs = if *constant { attr::ENUMERABLE } else { attr::WRITABLE | attr::ENUMERABLE };
                self.define_own_data(lex, name, Value::Uninit, attrs);
            }
        }
        for name in &declared.functions {
            let attrs = self.own_property_attrs(global, name);
            if attrs.is_none_or(|attrs| attrs & attr::CONFIGURABLE != 0) {
                let value = if attrs.is_some() { self.get_prop(global, name) } else { Value::Undefined };
                self.define_own_data(global, name, value, attr::WRITABLE | attr::ENUMERABLE | configurable);
            }
            self.realm.global_lex.var_names.insert(name.clone());
        }
        for name in &declared.vars {
            if !self.object_has_own_property(global, name) {
                self.define_own_data(global, name, Value::Undefined, attr::WRITABLE | attr::ENUMERABLE | configurable);
            }
            self.realm.global_lex.var_names.insert(name.clone());
        }
        for name in &declared.annex_b {
            if declared.functions.contains(name) || declared.vars.contains(name) || declared.lexical.iter().any(|(lexical, _)| lexical == name) {
                continue;
            }
            if self.has_lexical_binding(name) || !self.can_declare_global_var(name) {
                continue;
            }
            if !self.object_has_own_property(global, name) {
                self.define_own_data(global, name, Value::Undefined, attr::WRITABLE | attr::ENUMERABLE | configurable);
            }
            self.realm.global_lex.var_names.insert(name.clone());
        }
        Ok(())
    }
}
