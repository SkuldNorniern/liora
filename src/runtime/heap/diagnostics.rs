use super::Heap;
use crate::runtime::Value;

impl Heap {
    pub fn delete_builtin_prop(&mut self, builtin_id: u32, key: &str) {
        self.touch_all_props();
        self.deleted_builtin_props
            .entry(builtin_id)
            .or_default()
            .insert(key.to_string());
    }

    pub fn builtin_prop_deleted(&self, builtin_id: u32, key: &str) -> bool {
        self.deleted_builtin_props
            .get(&builtin_id)
            .is_some_and(|deleted| deleted.contains(key))
    }

    pub fn record_error_object(&mut self, object_id: usize) {
        self.error_object_ids.insert(object_id);
    }

    pub fn is_error_object(&self, object_id: usize) -> bool {
        self.error_object_ids.contains(&object_id)
    }

    fn constructor_name(&self, object_id: usize) -> Option<String> {
        let name = match self.get_prop(object_id, "constructor") {
            Value::Object(id) => self.get_prop(id, "name"),
            Value::Function(index) => self.get_function_prop(index, "name"),
            Value::DynamicFunction(index) => self.get_dynamic_function_prop(index, "name"),
            _ => return None,
        };
        match name {
            Value::String(name) if !name.is_empty() => Some(name.to_string()),
            _ => None,
        }
    }

    pub fn format_thrown_value(&self, value: &Value) -> String {
        match value {
            Value::Object(object_id) => {
                let name = match self.get_prop(*object_id, "name") {
                    Value::String(name) => name.to_string(),
                    _ => String::new(),
                };
                let name_string = if !name.is_empty() {
                    name
                } else if let Some(constructor) = self.constructor_name(*object_id) {
                    constructor
                } else if self.is_error_object(*object_id) {
                    "Error".to_string()
                } else {
                    String::new()
                };
                let message_value = self.get_prop(*object_id, "message");
                let message = match &message_value {
                    Value::String(message_text) => {
                        if message_text == "undefined" {
                            String::new()
                        } else {
                            message_text.clone().into()
                        }
                    }
                    Value::Undefined | Value::Null => String::new(),
                    _ => message_value.to_string(),
                };
                if self.is_error_object(*object_id) || !name_string.is_empty() || !message.is_empty() {
                    if message.is_empty() {
                        name_string
                    } else {
                        format!("{}: {}", name_string, message)
                    }
                } else {
                    "[object Object]".to_string()
                }
            }
            Value::Undefined => "thrown undefined".to_string(),
            _ => value.to_string(),
        }
    }
}
