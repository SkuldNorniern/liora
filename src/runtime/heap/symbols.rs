use super::Heap;
use crate::runtime::{JsStr, Value};

impl Heap {
    pub fn symbol_for(&mut self, key: &str) -> usize {
        if let Some(&symbol_id) = self.symbol_for_registry.get(key) {
            return symbol_id;
        }
        let symbol_id = self.alloc_user_symbol(Some(key.to_string()));
        self.symbol_for_registry.insert(key.to_string(), symbol_id);
        self.symbol_key_registry.insert(symbol_id, key.to_string());
        symbol_id
    }

    pub fn symbol_key_for(&self, symbol_id: usize) -> Option<&str> {
        self.symbol_key_registry
            .get(&symbol_id)
            .map(|key| key.as_str())
    }

    pub fn alloc_symbol(&mut self, description: Option<String>) -> usize {
        let symbol_id = self.symbols.len();
        self.symbols.push(description);
        symbol_id
    }

    /// A symbol all realms share: the first one makes it.
    pub(super) fn well_known_symbol(&mut self, description: Option<String>) -> usize {
        let known = if self.realm.number == 0 { None } else { self.symbols.iter().position(|known| *known == description) };
        known.unwrap_or_else(|| self.alloc_symbol(description))
    }

    /// The symbol a property key stands for (the inverse of `symbol_property_key`),
    /// or `None` for an ordinary string key.
    pub fn symbol_id_for_property_key(&self, key: &str) -> Option<usize> {
        if let Some(rest) = key.strip_prefix("\u{1}sym") {
            return rest.parse::<usize>().ok().filter(|id| self.user_symbols.contains(id));
        }
        if !key.starts_with("Symbol.") {
            return None;
        }
        self.symbols
            .iter()
            .enumerate()
            .find(|(id, description)| !self.user_symbols.contains(id) && description.as_deref() == Some(key))
            .map(|(id, _)| id)
    }

    /// The value a script sees for a property key: its symbol, or the string.
    pub fn property_key_value(&self, key: &str) -> Value {
        match self.symbol_id_for_property_key(key) {
            Some(id) => Value::Symbol(id),
            None => Value::String(JsStr::from_carrier(key)),
        }
    }

    pub fn symbol_description(&self, symbol_id: usize) -> Option<&str> {
        self.symbols
            .get(symbol_id)
            .and_then(|description| description.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_for_registers_reverse_lookup() {
        let mut heap = Heap::new();
        let symbol_id = heap.symbol_for("alpha");
        assert_eq!(heap.symbol_key_for(symbol_id), Some("alpha"));
    }

    #[test]
    fn symbol_key_for_ignores_non_registry_symbols() {
        let mut heap = Heap::new();
        let symbol_id = heap.alloc_symbol(Some("local".to_string()));
        assert_eq!(heap.symbol_key_for(symbol_id), None);
    }
}

impl Heap {
    /// A symbol made by `Symbol()`: its property key is unique to it, so two
    /// symbols with one description never share a property.
    pub fn alloc_user_symbol(&mut self, description: Option<String>) -> usize {
        let id = self.alloc_symbol(description);
        self.user_symbols.insert(id);
        id
    }

    /// The property key a symbol stands for. Well-known and registered symbols
    /// keep their description (the engine looks them up by it); user symbols
    /// use a key that no string can collide with and that enumeration hides.
    pub fn symbol_property_key(&self, id: usize) -> String {
        if self.user_symbols.contains(&id) {
            format!("\u{1}sym{id}")
        } else {
            self.symbol_description(id).map(str::to_string).unwrap_or_else(|| format!("Symbol.{id}"))
        }
    }
}
