use crate::runtime::JsStr;
use super::{Heap, b};
use crate::runtime::Value;
use crate::runtime::builtins;

impl Heap {
    pub(super) fn init_globals(&mut self) {
        let global_id = self.alloc_object();
        self.realm.global_object_id = global_id;

        let obj_proto_id = self.alloc_object();
        self.realm.object_prototype_id = Some(obj_proto_id);
        // The global object inherits from Object.prototype, as `window` does.
        self.set_prototype(global_id, Some(obj_proto_id));
        self.set_prop(
            obj_proto_id,
            "toString",
            Value::Builtin(b("Object", "toString")),
        );
        // Annex B: `__proto__` is a read-write accessor for the prototype.
        self.define_js_accessor(
            obj_proto_id,
            "__proto__",
            Some(Value::Builtin(b("Object", "protoGet"))),
            Some(Value::Builtin(b("Object", "protoSet"))),
        );
        self.set_own_property_attrs(obj_proto_id, "__proto__", crate::runtime::heap::property_map::attr::CONFIGURABLE);
        self.set_prop(
            obj_proto_id,
            "hasOwnProperty",
            Value::Builtin(b("Object", "hasOwnProperty")),
        );
        self.set_prop(
            obj_proto_id,
            "propertyIsEnumerable",
            Value::Builtin(b("Object", "propertyIsEnumerable")),
        );
        for name in ["__defineGetter__", "__defineSetter__", "__lookupGetter__", "__lookupSetter__"] {
            self.set_prop(obj_proto_id, name, Value::Builtin(b("Object", name)));
            self.set_own_property_attrs(obj_proto_id, name, crate::runtime::heap::property_map::attr::HIDDEN);
        }
        let obj_id = self.alloc_object();
        self.set_prop(obj_proto_id, "constructor", Value::Object(obj_id));
        self.set_prop(obj_proto_id, "valueOf", Value::Builtin(b("Object", "valueOf")));
        self.set_prop(obj_proto_id, "isPrototypeOf", Value::Builtin(b("Object", "isPrototypeOf")));
        self.set_prop(obj_proto_id, "toLocaleString", Value::Builtin(b("Object", "toLocaleString")));
        self.set_prop(obj_id, "prototype", Value::Object(obj_proto_id));
        self.set_prop(obj_id, "__call__", Value::Builtin(b("Object", "toObject")));
        self.set_prop(obj_id, "create", Value::Builtin(b("Object", "create")));
        self.set_prop(obj_id, "keys", Value::Builtin(b("Object", "keys")));
        self.set_prop(obj_id, "values", Value::Builtin(b("Object", "values")));
        self.set_prop(obj_id, "entries", Value::Builtin(b("Object", "entries")));
        self.set_prop(obj_id, "assign", Value::Builtin(b("Object", "assign")));
        self.set_prop(
            obj_id,
            "hasOwnProperty",
            Value::Builtin(b("Object", "hasOwnProperty")),
        );
        self.set_prop(
            obj_id,
            "preventExtensions",
            Value::Builtin(b("Object", "preventExtensions")),
        );
        self.set_prop(obj_id, "seal", Value::Builtin(b("Object", "seal")));
        self.set_prop(
            obj_id,
            "setPrototypeOf",
            Value::Builtin(b("Object", "setPrototypeOf")),
        );
        self.set_prop(
            obj_id,
            "propertyIsEnumerable",
            Value::Builtin(b("Object", "propertyIsEnumerable")),
        );
        self.set_prop(
            obj_id,
            "getPrototypeOf",
            Value::Builtin(b("Object", "getPrototypeOf")),
        );
        self.set_prop(obj_id, "freeze", Value::Builtin(b("Object", "freeze")));
        self.set_prop(
            obj_id,
            "isExtensible",
            Value::Builtin(b("Object", "isExtensible")),
        );
        self.set_prop(obj_id, "isFrozen", Value::Builtin(b("Object", "isFrozen")));
        self.set_prop(obj_id, "isSealed", Value::Builtin(b("Object", "isSealed")));
        self.set_prop(obj_id, "hasOwn", Value::Builtin(b("Object", "hasOwn")));
        self.set_prop(obj_id, "groupBy", Value::Builtin(b("Object", "groupBy")));
        self.set_prop(obj_id, "getOwnPropertyDescriptors", Value::Builtin(b("Object", "getOwnPropertyDescriptors")));
        self.set_prop(obj_id, "getOwnPropertySymbols", Value::Builtin(b("Object", "getOwnPropertySymbols")));
        self.set_prop(obj_id, "is", Value::Builtin(b("Object", "is")));
        self.set_prop(
            obj_id,
            "fromEntries",
            Value::Builtin(b("Object", "fromEntries")),
        );
        self.set_prop(
            obj_id,
            "getOwnPropertyDescriptor",
            Value::Builtin(b("Object", "getOwnPropertyDescriptor")),
        );
        self.set_prop(
            obj_id,
            "getOwnPropertyNames",
            Value::Builtin(b("Object", "getOwnPropertyNames")),
        );
        self.set_prop(
            obj_id,
            "defineProperty",
            Value::Builtin(b("Object", "defineProperty")),
        );
        self.set_prop(
            obj_id,
            "defineProperties",
            Value::Builtin(b("Object", "defineProperties")),
        );
        self.set_prop(global_id, "Object", Value::Object(obj_id));

        let arr_proto_id = self.alloc_object();
        self.set_prop(arr_proto_id, "push", Value::Builtin(b("Array", "push")));
        self.set_prop(arr_proto_id, "pop", Value::Builtin(b("Array", "pop")));
        self.set_prop(arr_proto_id, "slice", Value::Builtin(b("Array", "slice")));
        self.set_prop(arr_proto_id, "concat", Value::Builtin(b("Array", "concat")));
        self.set_prop(
            arr_proto_id,
            "indexOf",
            Value::Builtin(b("Array", "indexOf")),
        );
        self.set_prop(arr_proto_id, "join", Value::Builtin(b("Array", "join")));
        self.set_prop(arr_proto_id, "shift", Value::Builtin(b("Array", "shift")));
        self.set_prop(
            arr_proto_id,
            "unshift",
            Value::Builtin(b("Array", "unshift")),
        );
        self.set_prop(
            arr_proto_id,
            "reverse",
            Value::Builtin(b("Array", "reverse")),
        );
        self.set_prop(
            arr_proto_id,
            "includes",
            Value::Builtin(b("Array", "includes")),
        );
        self.set_prop(arr_proto_id, "at", Value::Builtin(b("Array", "at")));
        self.set_prop(arr_proto_id, "fill", Value::Builtin(b("Array", "fill")));
        self.set_prop(
            arr_proto_id,
            "lastIndexOf",
            Value::Builtin(b("Array", "lastIndexOf")),
        );
        self.set_prop(
            arr_proto_id,
            "toString",
            Value::Builtin(b("Array", "toString")),
        );
        self.set_prop(arr_proto_id, "length", Value::Int(0));
        self.set_own_property_attrs(arr_proto_id, "length", super::property_map::attr::WRITABLE);
        self.set_prop(arr_proto_id, "map", Value::Builtin(b("Array", "map")));
        self.set_prop(arr_proto_id, "reduce", Value::Builtin(b("Array", "reduce")));
        self.set_prop(
            arr_proto_id,
            "reduceRight",
            Value::Builtin(b("Array", "reduceRight")),
        );
        self.set_prop(arr_proto_id, "some", Value::Builtin(b("Array", "some")));
        self.set_prop(arr_proto_id, "every", Value::Builtin(b("Array", "every")));
        self.set_prop(
            arr_proto_id,
            "forEach",
            Value::Builtin(b("Array", "forEach")),
        );
        self.set_prop(arr_proto_id, "filter", Value::Builtin(b("Array", "filter")));
        self.set_prop(arr_proto_id, "splice", Value::Builtin(b("Array", "splice")));
        self.set_prop(arr_proto_id, "sort", Value::Builtin(b("Array", "sort")));
        self.set_prop(
            arr_proto_id,
            "toLocaleString",
            Value::Builtin(b("Array", "toLocaleString")),
        );
        self.set_prop(arr_proto_id, "values", Value::Builtin(b("Array", "values")));
        self.set_prop(arr_proto_id, "keys", Value::Builtin(b("Array", "keys")));
        self.set_prop(
            arr_proto_id,
            "entries",
            Value::Builtin(b("Array", "entries")),
        );
        self.set_prop(
            arr_proto_id,
            "Symbol.iterator",
            Value::Builtin(b("Array", "values")),
        );
        self.set_prop(arr_proto_id, "find", Value::Builtin(b("Array", "find")));
        self.set_prop(
            arr_proto_id,
            "findIndex",
            Value::Builtin(b("Array", "findIndex")),
        );
        self.set_prop(
            arr_proto_id,
            "findLast",
            Value::Builtin(b("Array", "findLast")),
        );
        self.set_prop(
            arr_proto_id,
            "findLastIndex",
            Value::Builtin(b("Array", "findLastIndex")),
        );
        self.set_prop(arr_proto_id, "flat", Value::Builtin(b("Array", "flat")));
        self.set_prop(
            arr_proto_id,
            "flatMap",
            Value::Builtin(b("Array", "flatMap")),
        );
        self.set_prop(
            arr_proto_id,
            "copyWithin",
            Value::Builtin(b("Array", "copyWithin")),
        );
        self.set_prop(
            arr_proto_id,
            "toReversed",
            Value::Builtin(b("Array", "toReversed")),
        );
        self.set_prop(
            arr_proto_id,
            "toSorted",
            Value::Builtin(b("Array", "toSorted")),
        );
        self.set_prop(
            arr_proto_id,
            "toSpliced",
            Value::Builtin(b("Array", "toSpliced")),
        );
        self.set_prop(arr_proto_id, "with", Value::Builtin(b("Array", "with")));
        self.realm.array_prototype_id = Some(arr_proto_id);
        if self.realm.number == 0 {
            self.array_prototype_id = Some(arr_proto_id);
        }

        let typed_array_proto_id = self.alloc_object();
        let typed_array_ctor_id = self.alloc_object();
        self.define_own_data(typed_array_ctor_id, "prototype", Value::Object(typed_array_proto_id), 0);
        self.set_prop(
            typed_array_proto_id,
            "constructor",
            Value::Object(typed_array_ctor_id),
        );
        self.realm.typed_array_constructor_id = Some(typed_array_ctor_id);
        self.realm.typed_array_prototype_id = Some(typed_array_proto_id);
        self.set_prop(typed_array_ctor_id, "__call__", Value::Builtin(b("TypedArray", "TypedArrayAbstract")));
        self.define_own_data(typed_array_ctor_id, "name", Value::String(JsStr::from("TypedArray".to_string())), super::property_map::attr::CONFIGURABLE);
        self.define_own_data(typed_array_ctor_id, "length", Value::Int(0), super::property_map::attr::CONFIGURABLE);

        let arr_id = self.alloc_object();
        self.set_prop(arr_id, "prototype", Value::Object(arr_proto_id));
        self.set_prop(arr_id, "isArray", Value::Builtin(b("Array", "isArray")));
        self.set_prop(arr_id, "from", Value::Builtin(b("Array", "from")));
        self.set_prop(arr_id, "of", Value::Builtin(b("Array", "of")));
        self.set_prop(arr_id, "__call__", Value::Builtin(b("Array", "create")));
        self.set_prop(global_id, "Array", Value::Object(arr_id));

        let math_id = self.alloc_object();
        self.set_prop(math_id, "floor", Value::Builtin(b("Math", "floor")));
        self.set_prop(math_id, "abs", Value::Builtin(b("Math", "abs")));
        self.set_prop(math_id, "min", Value::Builtin(b("Math", "min")));
        self.set_prop(math_id, "max", Value::Builtin(b("Math", "max")));
        self.set_prop(math_id, "pow", Value::Builtin(b("Math", "pow")));
        self.set_prop(math_id, "ceil", Value::Builtin(b("Math", "ceil")));
        self.set_prop(math_id, "round", Value::Builtin(b("Math", "round")));
        self.set_prop(math_id, "sqrt", Value::Builtin(b("Math", "sqrt")));
        self.set_prop(math_id, "random", Value::Builtin(b("Math", "random")));
        self.set_prop(math_id, "sign", Value::Builtin(b("Math", "sign")));
        self.set_prop(math_id, "trunc", Value::Builtin(b("Math", "trunc")));
        self.set_prop(
            math_id,
            "sumPrecise",
            Value::Builtin(b("Math", "sumPrecise")),
        );
        for name in [
            "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "sinh", "cosh", "tanh", "asinh",
            "acosh", "atanh", "exp", "expm1", "log", "log1p", "log10", "log2", "cbrt", "hypot",
            "clz32", "imul", "fround", "f16round",
        ] {
            self.set_prop(math_id, name, Value::Builtin(b("Math", name)));
        }
        for (name, value) in [
            ("E", std::f64::consts::E),
            ("LN10", std::f64::consts::LN_10),
            ("LN2", std::f64::consts::LN_2),
            ("LOG10E", std::f64::consts::LOG10_E),
            ("LOG2E", std::f64::consts::LOG2_E),
            ("PI", std::f64::consts::PI),
            ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
            ("SQRT2", std::f64::consts::SQRT_2),
        ] {
            self.set_prop(math_id, name, Value::Number(value));
            // Math constants are read-only, non-enumerable and non-configurable.
            self.set_own_property_attrs(math_id, name, 0);
        }
        self.define_own_data(math_id, "Symbol.toStringTag", Value::String(JsStr::from("Math".to_string())), super::property_map::attr::CONFIGURABLE);
        self.set_prop(global_id, "Math", Value::Object(math_id));

        let json_id = self.alloc_object();
        self.set_prop(json_id, "parse", Value::Builtin(b("Json", "parse")));
        self.set_prop(json_id, "stringify", Value::Builtin(b("Json", "stringify")));
        self.set_prop(json_id, "rawJSON", Value::Builtin(b("Json", "rawJSON")));
        self.set_prop(json_id, "isRawJSON", Value::Builtin(b("Json", "isRawJSON")));
        self.set_prop(json_id, "Symbol.toStringTag", Value::String(JsStr::from("JSON".to_string())));
        self.set_own_property_attrs(json_id, "Symbol.toStringTag", super::property_map::attr::CONFIGURABLE);
        self.set_prop(global_id, "JSON", Value::Object(json_id));

        let str_proto_id = self.alloc_object();
        self.install_wrapped_primitive(str_proto_id, Value::String(crate::runtime::JsStr::default()));
        self.set_prop(str_proto_id, "split", Value::Builtin(b("String", "split")));
        self.set_prop(str_proto_id, "match", Value::Builtin(b("String", "match")));
        self.set_prop(
            str_proto_id,
            "matchAll",
            Value::Builtin(b("String", "matchAll")),
        );
        self.set_prop(
            str_proto_id,
            "search",
            Value::Builtin(b("String", "search")),
        );
        self.set_prop(
            str_proto_id,
            "replace",
            Value::Builtin(b("String", "replace")),
        );
        self.set_prop(
            str_proto_id,
            "replaceAll",
            Value::Builtin(b("String", "replaceAll")),
        );
        self.set_prop(str_proto_id, "trim", Value::Builtin(b("String", "trim")));
        self.set_prop(
            str_proto_id,
            "startsWith",
            Value::Builtin(b("String", "startsWith")),
        );
        self.set_prop(
            str_proto_id,
            "endsWith",
            Value::Builtin(b("String", "endsWith")),
        );
        self.set_prop(
            str_proto_id,
            "toLowerCase",
            Value::Builtin(b("String", "toLowerCase")),
        );
        self.set_prop(
            str_proto_id,
            "toUpperCase",
            Value::Builtin(b("String", "toUpperCase")),
        );
        self.set_prop(str_proto_id, "Symbol.iterator", Value::Builtin(b("String", "symbol_iterator")));
        self.set_prop(
            str_proto_id,
            "charAt",
            Value::Builtin(b("String", "charAt")),
        );
        self.set_prop(
            str_proto_id,
            "charCodeAt",
            Value::Builtin(b("String", "charCodeAt")),
        );
        self.set_prop(
            str_proto_id,
            "codePointAt",
            Value::Builtin(b("String", "codePointAt")),
        );
        self.set_prop(str_proto_id, "at", Value::Builtin(b("String", "at")));
        self.set_prop(
            str_proto_id,
            "includes",
            Value::Builtin(b("String", "includes")),
        );
        self.set_prop(
            str_proto_id,
            "padStart",
            Value::Builtin(b("String", "padStart")),
        );
        self.set_prop(
            str_proto_id,
            "padEnd",
            Value::Builtin(b("String", "padEnd")),
        );
        self.set_prop(
            str_proto_id,
            "indexOf",
            Value::Builtin(b("Array", "indexOf")),
        );
        self.set_prop(
            str_proto_id,
            "lastIndexOf",
            Value::Builtin(b("Array", "lastIndexOf")),
        );
        self.set_prop(
            str_proto_id,
            "repeat",
            Value::Builtin(b("String", "repeat")),
        );
        self.set_prop(
            str_proto_id,
            "anchor",
            Value::Builtin(b("String", "anchor")),
        );
        self.set_prop(str_proto_id, "big", Value::Builtin(b("String", "big")));
        self.set_prop(str_proto_id, "blink", Value::Builtin(b("String", "blink")));
        self.set_prop(str_proto_id, "bold", Value::Builtin(b("String", "bold")));
        self.set_prop(str_proto_id, "fixed", Value::Builtin(b("String", "fixed")));
        self.set_prop(
            str_proto_id,
            "fontcolor",
            Value::Builtin(b("String", "fontcolor")),
        );
        self.set_prop(
            str_proto_id,
            "fontsize",
            Value::Builtin(b("String", "fontsize")),
        );
        self.set_prop(
            str_proto_id,
            "italics",
            Value::Builtin(b("String", "italics")),
        );
        self.set_prop(str_proto_id, "link", Value::Builtin(b("String", "link")));
        self.set_prop(str_proto_id, "small", Value::Builtin(b("String", "small")));
        self.set_prop(
            str_proto_id,
            "strike",
            Value::Builtin(b("String", "strike")),
        );
        self.set_prop(str_proto_id, "sub", Value::Builtin(b("String", "sub")));
        self.set_prop(
            str_proto_id,
            "substring",
            Value::Builtin(b("String", "substring")),
        );
        self.set_prop(
            str_proto_id,
            "substr",
            Value::Builtin(b("String", "substr")),
        );
        self.set_prop(str_proto_id, "sup", Value::Builtin(b("String", "sup")));
        self.set_prop(
            str_proto_id,
            "trimLeft",
            Value::Builtin(b("String", "trimStart")),
        );
        self.set_prop(
            str_proto_id,
            "trimStart",
            Value::Builtin(b("String", "trimStart")),
        );
        self.set_prop(
            str_proto_id,
            "trimRight",
            Value::Builtin(b("String", "trimEnd")),
        );
        self.set_prop(
            str_proto_id,
            "trimEnd",
            Value::Builtin(b("String", "trimEnd")),
        );
        let str_id = self.alloc_object();
        self.set_prop(str_id, "prototype", Value::Object(str_proto_id));
        for name in [
            "slice", "indexOf", "lastIndexOf", "concat", "localeCompare", "normalize", "isWellFormed",
            "toWellFormed", "valueOf", "toString", "includes", "padStart", "padEnd", "codePointAt",
            "at", "repeat", "charCodeAt", "trimStart", "trimEnd",
        ] {
            self.set_prop(str_proto_id, name, Value::Builtin(b("String", name)));
        }
        self.set_prop(str_proto_id, "toLocaleLowerCase", Value::Builtin(b("String", "toLocaleLowerCase")));
        self.set_prop(str_proto_id, "toLocaleUpperCase", Value::Builtin(b("String", "toLocaleUpperCase")));
        self.set_prop(str_proto_id, "trimLeft", Value::Builtin(b("String", "trimStart")));
        self.set_prop(str_proto_id, "trimRight", Value::Builtin(b("String", "trimEnd")));
        self.set_prop(str_proto_id, "constructor", Value::Object(str_id));
        self.set_prop(str_id, "fromCodePoint", Value::Builtin(b("String", "fromCodePoint")));
        self.set_prop(str_id, "raw", Value::Builtin(b("String", "raw")));
        self.set_prop(str_id, "__call__", Value::Builtin(b("Type", "String")));
        self.set_prop(
            str_id,
            "fromCharCode",
            Value::Builtin(b("String", "fromCharCode")),
        );
        self.set_prop(global_id, "String", Value::Object(str_id));

        let num_id = self.alloc_object();
        self.set_prop(num_id, "__call__", Value::Builtin(b("Type", "Number")));
        self.set_prop(num_id, "EPSILON", Value::Number(2.0_f64.powi(-52)));
        self.set_prop(num_id, "NaN", Value::Number(f64::NAN));
        self.set_prop(num_id, "POSITIVE_INFINITY", Value::Number(f64::INFINITY));
        self.set_prop(num_id, "NEGATIVE_INFINITY", Value::Number(f64::NEG_INFINITY));
        self.set_prop(num_id, "MAX_VALUE", Value::Number(f64::MAX));
        self.set_prop(num_id, "MIN_VALUE", Value::Number(f64::from_bits(1)));
        self.set_prop(
            num_id,
            "MIN_SAFE_INTEGER",
            Value::Number(-9007199254740991.0),
        );
        self.set_prop(
            num_id,
            "MAX_SAFE_INTEGER",
            Value::Number(9007199254740991.0),
        );
        // Number's constants are read-only, non-enumerable and non-configurable.
        for name in ["EPSILON", "NaN", "POSITIVE_INFINITY", "NEGATIVE_INFINITY", "MAX_VALUE", "MIN_VALUE", "MIN_SAFE_INTEGER", "MAX_SAFE_INTEGER"] {
            self.set_own_property_attrs(num_id, name, 0);
        }
        self.set_prop(
            num_id,
            "isInteger",
            Value::Builtin(b("Number", "isInteger")),
        );
        self.set_prop(
            num_id,
            "isSafeInteger",
            Value::Builtin(b("Number", "isSafeInteger")),
        );
        self.set_prop(num_id, "isFinite", Value::Builtin(b("Number", "isFinite")));
        self.set_prop(num_id, "isNaN", Value::Builtin(b("Number", "isNaN")));
        self.set_prop(num_id, "parseFloat", Value::Builtin(b("Global", "parseFloat")));
        self.set_prop(num_id, "parseInt", Value::Builtin(b("Global", "parseInt")));
        let num_proto_id = self.alloc_object();
        for (name, category) in [
            ("toString", "primitiveToString"),
            ("toFixed", "toFixed"),
            ("toPrecision", "toPrecision"),
            ("toExponential", "toExponential"),
            ("toLocaleString", "toLocaleString"),
            ("valueOf", "primitiveValueOf"),
        ] {
            self.set_prop(num_proto_id, name, Value::Builtin(b("Number", category)));
        }
        self.install_wrapped_primitive(num_proto_id, Value::Int(0));
        self.set_prop(num_proto_id, "constructor", Value::Object(num_id));
        self.set_prop(num_id, "prototype", Value::Object(num_proto_id));
        self.set_prop(global_id, "Number", Value::Object(num_id));

        let bool_id = self.alloc_object();
        let bool_proto_id = self.alloc_object();
        self.set_prop(bool_id, "__call__", Value::Builtin(b("Type", "Boolean")));
        self.set_prop(bool_id, "prototype", Value::Object(bool_proto_id));
        self.install_wrapped_primitive(bool_proto_id, Value::Bool(false));
        self.set_prop(bool_proto_id, "constructor", Value::Object(bool_id));
        self.set_prop(bool_proto_id, "toString", Value::Builtin(b("Boolean", "toString")));
        self.set_prop(bool_proto_id, "valueOf", Value::Builtin(b("Boolean", "valueOf")));
        self.set_prop(global_id, "Boolean", Value::Object(bool_id));

        let err_id = self.alloc_object();
        self.set_prop(err_id, "isError", Value::Builtin(b("Error", "isError")));
        self.set_prop(err_id, "captureStackTrace", Value::Builtin(b("Error", "captureStackTrace")));
        self.set_prop(err_id, "stackTraceLimit", Value::Int(10));
        self.set_prop(err_id, "__call__", Value::Builtin(b("Type", "Error")));
        self.set_prop(global_id, "Error", Value::Object(err_id));

        let ref_err_id = self.alloc_object();
        self.set_prop(
            ref_err_id,
            "name",
            Value::String(JsStr::from("ReferenceError".to_string())),
        );
        self.set_prop(
            ref_err_id,
            "__call__",
            Value::Builtin(b("Error", "ReferenceError")),
        );
        self.set_prop(global_id, "ReferenceError", Value::Object(ref_err_id));

        let type_err_id = self.alloc_object();
        self.set_prop(type_err_id, "name", Value::String(JsStr::from("TypeError".to_string())));
        self.set_prop(
            type_err_id,
            "__call__",
            Value::Builtin(b("Error", "TypeError")),
        );
        self.set_prop(global_id, "TypeError", Value::Object(type_err_id));

        let range_err_id = self.alloc_object();
        self.set_prop(
            range_err_id,
            "name",
            Value::String(JsStr::from("RangeError".to_string())),
        );
        self.set_prop(
            range_err_id,
            "__call__",
            Value::Builtin(b("Error", "RangeError")),
        );
        self.set_prop(global_id, "RangeError", Value::Object(range_err_id));

        let syntax_err_id = self.alloc_object();
        self.set_prop(
            syntax_err_id,
            "name",
            Value::String(JsStr::from("SyntaxError".to_string())),
        );
        self.set_prop(
            syntax_err_id,
            "__call__",
            Value::Builtin(b("Error", "SyntaxError")),
        );
        self.set_prop(global_id, "SyntaxError", Value::Object(syntax_err_id));

        let uri_err_id = self.alloc_object();
        self.set_prop(uri_err_id, "name", Value::String(JsStr::from("URIError".to_string())));
        self.set_prop(
            uri_err_id,
            "__call__",
            Value::Builtin(b("Error", "URIError")),
        );
        self.set_prop(global_id, "URIError", Value::Object(uri_err_id));

        let eval_err_id = self.alloc_object();
        self.set_prop(eval_err_id, "name", Value::String(JsStr::from("EvalError".to_string())));
        self.set_prop(
            eval_err_id,
            "__call__",
            Value::Builtin(b("Error", "EvalError")),
        );
        self.set_prop(global_id, "EvalError", Value::Object(eval_err_id));

        let aggregate_err_id = self.alloc_object();
        self.set_prop(
            aggregate_err_id,
            "name",
            Value::String(JsStr::from("AggregateError".to_string())),
        );
        self.set_prop(
            aggregate_err_id,
            "__call__",
            Value::Builtin(b("Error", "AggregateError")),
        );
        self.define_own_data(aggregate_err_id, "length", Value::Int(2), super::property_map::attr::CONFIGURABLE);
        self.set_prop(global_id, "AggregateError", Value::Object(aggregate_err_id));

        let error_proto_id = self.alloc_object();
        self.set_prop(err_id, "prototype", Value::Object(error_proto_id));
        self.set_prop(error_proto_id, "toString", Value::Builtin(b("Error", "toString")));
        self.set_prop(error_proto_id, "name", Value::String(JsStr::from("Error".to_string())));
        self.set_prop(error_proto_id, "message", Value::String(JsStr::from(String::new())));

        let reference_error_proto_id = self.alloc_object();
        self.set_prototype(reference_error_proto_id, Some(error_proto_id));
        self.set_prop(
            ref_err_id,
            "prototype",
            Value::Object(reference_error_proto_id),
        );

        let type_error_proto_id = self.alloc_object();
        self.set_prototype(type_error_proto_id, Some(error_proto_id));
        self.set_prop(type_err_id, "prototype", Value::Object(type_error_proto_id));

        let range_error_proto_id = self.alloc_object();
        self.set_prototype(range_error_proto_id, Some(error_proto_id));
        self.set_prop(
            range_err_id,
            "prototype",
            Value::Object(range_error_proto_id),
        );

        let syntax_error_proto_id = self.alloc_object();
        self.set_prototype(syntax_error_proto_id, Some(error_proto_id));
        self.set_prop(
            syntax_err_id,
            "prototype",
            Value::Object(syntax_error_proto_id),
        );

        let uri_error_proto_id = self.alloc_object();
        self.set_prototype(uri_error_proto_id, Some(error_proto_id));
        self.set_prop(uri_err_id, "prototype", Value::Object(uri_error_proto_id));

        let eval_error_proto_id = self.alloc_object();
        self.set_prototype(eval_error_proto_id, Some(error_proto_id));
        self.set_prop(eval_err_id, "prototype", Value::Object(eval_error_proto_id));

        let aggregate_error_proto_id = self.alloc_object();
        self.set_prototype(aggregate_error_proto_id, Some(error_proto_id));
        self.set_prop(
            aggregate_err_id,
            "prototype",
            Value::Object(aggregate_error_proto_id),
        );
        let hidden = super::property_map::attr::HIDDEN;
        for (proto, name) in [
            (reference_error_proto_id, "ReferenceError"),
            (type_error_proto_id, "TypeError"),
            (range_error_proto_id, "RangeError"),
            (syntax_error_proto_id, "SyntaxError"),
            (uri_error_proto_id, "URIError"),
            (eval_error_proto_id, "EvalError"),
            (aggregate_error_proto_id, "AggregateError"),
        ] {
            self.define_own_data(proto, "name", Value::String(JsStr::from(name.to_string())), hidden);
            self.define_own_data(proto, "message", Value::String(JsStr::from(String::new())), hidden);
        }

        let regexp_proto_id = self.alloc_object();
        self.realm.regexp_prototype_id = Some(regexp_proto_id);
        self.set_prop(regexp_proto_id, "exec", Value::Builtin(b("RegExp", "exec")));
        self.set_prop(regexp_proto_id, "toString", Value::Builtin(b("RegExp", "toString")));
        self.set_prop(regexp_proto_id, "test", Value::Builtin(b("RegExp", "test")));
        // Flags and source are accessors on the prototype, not per-instance data.
        for (name, getter) in [
            ("source", "get_source"),
            ("flags", "get_flags"),
            ("global", "get_global"),
            ("ignoreCase", "get_ignoreCase"),
            ("multiline", "get_multiline"),
            ("dotAll", "get_dotAll"),
            ("unicode", "get_unicode"),
            ("unicodeSets", "get_unicodeSets"),
            ("sticky", "get_sticky"),
            ("hasIndices", "get_hasIndices"),
        ] {
            self.define_js_accessor(regexp_proto_id, name, Some(Value::Builtin(b("RegExp", getter))), Some(Value::Undefined));
        }
        self.set_prop(
            regexp_proto_id,
            "compile",
            Value::Builtin(b("RegExp", "compile")),
        );
        self.set_prop(
            regexp_proto_id,
            "Symbol.match",
            Value::Builtin(b("RegExp", "symbol_match")),
        );
        self.set_prop(
            regexp_proto_id,
            "Symbol.search",
            Value::Builtin(b("RegExp", "symbol_search")),
        );
        self.set_prop(regexp_proto_id, "Symbol.matchAll", Value::Builtin(b("RegExp", "symbol_matchAll")));
        self.set_prop(
            regexp_proto_id,
            "Symbol.replace",
            Value::Builtin(b("RegExp", "symbol_replace")),
        );
        self.set_prop(
            regexp_proto_id,
            "Symbol.split",
            Value::Builtin(b("RegExp", "symbol_split")),
        );
        let regexp_id = self.alloc_object();
        self.set_prop(regexp_id, "prototype", Value::Object(regexp_proto_id));
        self.set_prop(regexp_proto_id, "constructor", Value::Object(regexp_id));
        self.set_prop(regexp_id, "escape", Value::Builtin(b("RegExp", "escape")));
        self.set_prop(regexp_id, "__call__", Value::Builtin(b("RegExp", "create")));
        for (key, getter, setter) in [
            ("$1", "legacy_get_paren1", None),
            ("$2", "legacy_get_paren2", None),
            ("$3", "legacy_get_paren3", None),
            ("$4", "legacy_get_paren4", None),
            ("$5", "legacy_get_paren5", None),
            ("$6", "legacy_get_paren6", None),
            ("$7", "legacy_get_paren7", None),
            ("$8", "legacy_get_paren8", None),
            ("$9", "legacy_get_paren9", None),
            ("input", "legacy_get_input", Some("legacy_set_input")),
            ("$_", "legacy_get_input", Some("legacy_set_input")),
            ("lastMatch", "legacy_get_last_match", None),
            ("$&", "legacy_get_last_match", None),
            ("lastParen", "legacy_get_last_paren", None),
            ("$+", "legacy_get_last_paren", None),
            ("leftContext", "legacy_get_left_context", None),
            ("$`", "legacy_get_left_context", None),
            ("rightContext", "legacy_get_right_context", None),
            ("$'", "legacy_get_right_context", None),
        ] {
            let setter = setter.map_or(Value::Undefined, |name| Value::Builtin(b("RegExp", name)));
            self.define_js_accessor(regexp_id, key, Some(Value::Builtin(b("RegExp", getter))), Some(setter));
            self.set_own_property_attrs(regexp_id, key, super::property_map::attr::CONFIGURABLE);
        }
        self.set_prop(global_id, "RegExp", Value::Object(regexp_id));

        // Map, Set, WeakMap and WeakSet: constructors called through
        // `__call__`, methods on their prototypes. Instances are `Value::Map`
        // / `Value::Set`, whose methods `props` also resolves directly.
        for (name, construct, methods) in [
            ("Map", ("Map", "create"), &["get", "set", "has", "delete", "clear", "forEach", "entries", "keys", "values", "getOrInsert", "getOrInsertComputed"][..]),
            ("Set", ("Set", "create"), &["add", "has", "delete", "clear", "forEach", "entries", "values", "keys", "union", "intersection", "difference", "symmetricDifference", "isSubsetOf", "isSupersetOf", "isDisjointFrom"][..]),
            ("WeakMap", ("WeakMap", "create"), &["get", "set", "has", "delete", "getOrInsert", "getOrInsertComputed"][..]),
            ("WeakSet", ("WeakSet", "create"), &["add", "has", "delete"][..]),
        ] {
            let ctor = self.alloc_object();
            let proto = self.alloc_object();
            let category = if name.ends_with("Map") { "Map" } else { "Set" };
            let owner = if name.starts_with("Weak") { name } else { category };
            for method in methods {
                // Set.prototype.keys is the same function object as values.
                let implementation = if category == "Set" && *method == "keys" { "values" } else { method };
                self.set_prop(proto, method, Value::Builtin(b(owner, implementation)));
            }
            // The default iterator is the same function object as `values` (Set) or `entries` (Map).
            match name {
                "Set" => self.set_prop(proto, "Symbol.iterator", Value::Builtin(b("Set", "values"))),
                "Map" => self.set_prop(proto, "Symbol.iterator", Value::Builtin(b("Map", "entries"))),
                _ => {}
            }
            if name == "Map" || name == "Set" {
                self.define_js_accessor(proto, "size", Some(Value::Builtin(b(category, "get_size"))), Some(Value::Undefined));
            }
            self.define_own_data(proto, "Symbol.toStringTag", Value::String(JsStr::from(name)), super::property_map::attr::CONFIGURABLE);
            self.set_prop(ctor, "__call__", Value::Builtin(b(construct.0, construct.1)));
            self.set_prop(ctor, "prototype", Value::Object(proto));
            self.set_prop(proto, "constructor", Value::Object(ctor));
            self.set_prop(global_id, name, Value::Object(ctor));
        }
        if let Value::Object(map_ctor) = self.get_global("Map") {
            self.set_prop(map_ctor, "groupBy", Value::Builtin(b("Map", "groupBy")));
        }

        // The WebAssembly primitives `src/wasm/api.js` builds the JS API on;
        // that script removes this global once it has taken them.
        let wasm_native_id = self.alloc_object();
        for name in [
            "compile", "moduleInfo", "instantiate", "exports", "funcType", "hostFunction", "start", "run", "resume",
            "memoryNew", "memoryBuffer", "memoryGrow", "tableNew", "tableLength", "tableGet", "tableSet", "tableGrow",
            "globalNew", "globalGet", "globalSet",
        ] {
            self.set_prop(wasm_native_id, name, Value::Builtin(b("WasmNative", name)));
        }
        self.set_prop(global_id, "liora_wasm", Value::Object(wasm_native_id));
        let date_id = self.alloc_object();
        let date_proto_id = self.alloc_object();
        for &name in builtins::DATE_PROTOTYPE_METHODS {
            self.set_prop(date_proto_id, name, Value::Builtin(b("Date", name)));
        }
        self.set_prop(date_proto_id, "toGMTString", Value::Builtin(b("Date", "toUTCString")));
        self.define_own_data(date_proto_id, "Symbol.toPrimitive", Value::Builtin(b("Date", "toPrimitive")), super::property_map::attr::CONFIGURABLE);
        self.set_prop(date_id, "prototype", Value::Object(date_proto_id));
        self.set_prop(date_id, "__call__", Value::Builtin(b("Date", "create")));
        self.set_prop(date_id, "now", Value::Builtin(b("Date", "now")));
        self.set_prop(date_id, "UTC", Value::Builtin(b("Date", "UTC")));
        self.set_prop(date_id, "parse", Value::Builtin(b("Date", "parse")));
        self.set_prop(date_id, "getTime", Value::Builtin(b("Date", "getTime")));
        self.set_prop(date_id, "toString", Value::Builtin(b("Date", "toString")));
        self.set_prop(
            date_id,
            "toISOString",
            Value::Builtin(b("Date", "toISOString")),
        );
        self.set_prop(global_id, "Date", Value::Object(date_id));
        // For `realm/intl.js`, which takes it off the global object.
        let zone_id = self.alloc_object();
        self.set_prop(zone_id, "name", Value::Builtin(b("Date", "zoneName")));
        self.set_prop(zone_id, "offset", Value::Builtin(b("Date", "zoneOffset")));
        self.set_prop(global_id, "liora_zone", Value::Object(zone_id));
        let locale_id = self.alloc_object();
        self.set_prop(locale_id, "info", Value::Builtin(b("Temporal", "info")));
        self.set_prop(locale_id, "offset", Value::Builtin(b("Temporal", "offset")));
        self.set_prop(locale_id, "fields", Value::Builtin(b("Temporal", "fields")));
        self.set_prop(locale_id, "zoneId", Value::Builtin(b("Temporal", "zoneId")));
        self.set_prop(global_id, "liora_temporal", Value::Object(locale_id));
        self.realm.temporal.helpers = Some(locale_id);
        let intl_id = self.alloc_object();
        for name in ["canon", "make", "part", "maximize", "minimize", "info", "values", "nf", "nfs", "nfr", "pluralSelect", "pluralCategories", "avail", "curdigits", "nuKnown", "nuDefault", "list", "rtf", "dur", "dtf", "dtt", "dtp", "dtr", "dget", "coll", "seg", "dname", "lcase"] {
            self.set_prop(intl_id, name, Value::Builtin(b("Intl", name)));
        }
        self.set_prop(global_id, "liora_intl", Value::Object(intl_id));
        let shadow_id = self.alloc_object();
        for name in ["open", "isRealm", "keep", "wrapperOf", "importer", "describe", "evaluate"] {
            self.set_prop(shadow_id, name, Value::Builtin(b("ShadowRealm", name)));
        }
        self.set_prop(global_id, "liora_shadow", Value::Object(shadow_id));
        // For `realm/generic.js`, likewise.
        let generic_id = self.alloc_object();
        self.set_prop(generic_id, "performThen", Value::Builtin(b("Promise", "performThen")));
        self.set_prop(generic_id, "isPromise", Value::Builtin(b("Promise", "isPromise")));
        self.set_prop(generic_id, "isProxy", Value::Builtin(b("Proxy", "isProxy")));
        self.set_prop(generic_id, "matchIterator", Value::Builtin(b("Iterator", "matches")));
        for name in ["homeOf", "isForeignArray"] {
            self.set_prop(generic_id, name, Value::Builtin(b("Proxy", name)));
        }
        self.set_prop(generic_id, "wrapperKind", Value::Builtin(b("Json", "wrapperKind")));
        self.set_prop(generic_id, "exec", Value::Builtin(b("RegExp", "exec")));
        self.set_prop(generic_id, "nativeSort", Value::Builtin(b("ArrayNative", "sort")));
        self.set_prop(generic_id, "nativeJoin", Value::Builtin(b("ArrayNative", "join")));
        self.set_prop(generic_id, "addToGroup", Value::Builtin(b("ArrayNative", "group")));
        self.set_prop(global_id, "liora_generic", Value::Object(generic_id));
        self.realm.generic_builtins_id = Some(generic_id);
        let typed_id = self.alloc_object();
        for name in ["taKind", "taLength", "taOffset", "taBuffer", "taTracking", "taNew", "taCopy", "taSort", "taSearch", "taMap", "taFilter", "taSortBy", "taFill", "taReverse", "taJoin", "taFromList", "bufKind", "bufState", "bufLength", "bufMax", "bufNew", "bufResize", "bufCopy", "bufTransfer", "bufFreeze", "dvNew", "dvLength", "dvOffset", "dvBuffer", "atomicRmw", "atomicCompareExchange", "atomicLoad", "atomicStore", "atomicWait", "atomicNotify", "atomicWaitAsync"] {
            self.set_prop(typed_id, name, Value::Builtin(b("TypedKernel", name)));
        }
        self.set_prop(global_id, "liora_typed", Value::Object(typed_id));

        self.set_prop(global_id, "NaN", Value::Number(f64::NAN));
        self.set_prop(global_id, "Infinity", Value::Number(f64::INFINITY));
        self.set_prop(global_id, "globalThis", Value::Object(global_id));

        let sym_match = self.well_known_symbol(Some("Symbol.match".to_string()));
        let sym_replace = self.well_known_symbol(Some("Symbol.replace".to_string()));
        let sym_search = self.well_known_symbol(Some("Symbol.search".to_string()));
        let sym_split = self.well_known_symbol(Some("Symbol.split".to_string()));
        let sym_iterator = self.well_known_symbol(Some("Symbol.iterator".to_string()));
        let sym_species = self.well_known_symbol(Some("Symbol.species".to_string()));
        let sym_to_string_tag = self.well_known_symbol(Some("Symbol.toStringTag".to_string()));
        let sym_unscopables = self.well_known_symbol(Some("Symbol.unscopables".to_string()));
        let sym_dispose = self.well_known_symbol(Some("Symbol.dispose".to_string()));
        let sym_has_instance = self.well_known_symbol(Some("Symbol.hasInstance".to_string()));
        let symbol_id = self.alloc_object();
        self.set_prop(symbol_id, "__call__", Value::Builtin(b("Symbol", "create")));
        let symbol_proto_id = self.alloc_object();
        self.set_prop(symbol_id, "prototype", Value::Object(symbol_proto_id));
        self.set_prop(symbol_proto_id, "constructor", Value::Object(symbol_id));
        self.set_prop(symbol_proto_id, "toString", Value::Builtin(b("Symbol", "toString")));
        self.set_prop(symbol_proto_id, "valueOf", Value::Builtin(b("Symbol", "valueOf")));
        self.set_prop(symbol_proto_id, "Symbol.toStringTag", Value::String("Symbol".into()));
        self.set_own_property_attrs(symbol_proto_id, "Symbol.toStringTag", super::property_map::attr::CONFIGURABLE);
        self.define_own_data(symbol_proto_id, "Symbol.toPrimitive", Value::Builtin(b("Symbol", "toPrimitive")), super::property_map::attr::CONFIGURABLE);
        self.define_js_accessor(symbol_proto_id, "description", Some(Value::Builtin(b("Symbol", "description"))), Some(Value::Undefined));
        self.set_own_property_attrs(symbol_proto_id, "description", super::property_map::attr::CONFIGURABLE);
        self.set_prop(symbol_id, "for", Value::Builtin(b("Symbol", "for")));
        self.set_prop(symbol_id, "keyFor", Value::Builtin(b("Symbol", "keyFor")));
        self.set_prop(symbol_id, "match", Value::Symbol(sym_match));
        self.set_prop(symbol_id, "replace", Value::Symbol(sym_replace));
        self.set_prop(symbol_id, "search", Value::Symbol(sym_search));
        self.set_prop(symbol_id, "split", Value::Symbol(sym_split));
        self.set_prop(symbol_id, "iterator", Value::Symbol(sym_iterator));
        self.set_prop(symbol_id, "species", Value::Symbol(sym_species));
        self.set_prop(symbol_id, "toStringTag", Value::Symbol(sym_to_string_tag));
        self.set_prop(symbol_id, "unscopables", Value::Symbol(sym_unscopables));
        self.set_prop(symbol_id, "dispose", Value::Symbol(sym_dispose));
        self.set_prop(symbol_id, "hasInstance", Value::Symbol(sym_has_instance));
        for name in ["asyncIterator", "toPrimitive", "isConcatSpreadable", "matchAll", "asyncDispose"] {
            let symbol = self.well_known_symbol(Some(format!("Symbol.{name}")));
            self.set_prop(symbol_id, name, Value::Symbol(symbol));
        }
        // The well-known symbols never change.
        for name in ["match", "replace", "search", "split", "iterator", "species", "toStringTag", "unscopables", "dispose", "hasInstance",
            "asyncIterator", "toPrimitive", "isConcatSpreadable", "matchAll", "asyncDispose"] {
            self.set_own_property_attrs(symbol_id, name, 0);
        }
        self.set_prop(global_id, "Symbol", Value::Object(symbol_id));
        if let Some(array_proto) = self.realm.array_prototype_id {
            let unscopables = self.alloc_object_with_prototype(None);
            for name in ["at", "copyWithin", "entries", "fill", "find", "findIndex", "findLast", "findLastIndex", "flat", "flatMap", "includes", "keys", "toReversed", "toSorted", "toSpliced", "values"] {
                self.set_prop(unscopables, name, Value::Bool(true));
            }
            self.define_own_data(array_proto, "Symbol.unscopables", Value::Object(unscopables), super::property_map::attr::CONFIGURABLE);
        }

        let console_id = self.alloc_object();
        for method in ["log", "info", "debug", "warn", "error", "dir"] {
            self.set_prop(console_id, method, Value::Builtin(b("Host", "print")));
        }
        self.set_prop(global_id, "console", Value::Object(console_id));

        self.set_prop(global_id, "print", Value::Builtin(b("Host", "print")));
        self.set_prop(global_id, "eval", Value::Builtin(b("Global", "eval")));
        self.set_prop(
            global_id,
            "encodeURI",
            Value::Builtin(b("Global", "encodeURI")),
        );
        self.set_prop(
            global_id,
            "encodeURIComponent",
            Value::Builtin(b("Global", "encodeURIComponent")),
        );
        self.set_prop(
            global_id,
            "decodeURI",
            Value::Builtin(b("Global", "decodeURI")),
        );
        self.set_prop(
            global_id,
            "decodeURIComponent",
            Value::Builtin(b("Global", "decodeURIComponent")),
        );
        self.set_prop(
            global_id,
            "parseInt",
            Value::Builtin(b("Global", "parseInt")),
        );
        self.set_prop(
            global_id,
            "parseFloat",
            Value::Builtin(b("Global", "parseFloat")),
        );
        self.set_prop(global_id, "escape", Value::Builtin(b("Global", "escape")));
        self.set_prop(
            global_id,
            "unescape",
            Value::Builtin(b("Global", "unescape")),
        );
        self.init_typed_arrays(global_id);
        let func_proto_id = self.alloc_object();
        self.set_prop(func_proto_id, "call", Value::Builtin(b("Function", "call")));
        self.set_prop(func_proto_id, "bind", Value::Builtin(b("Function", "bind")));
        self.set_prop(
            func_proto_id,
            "apply",
            Value::Builtin(b("Function", "apply")),
        );
        self.set_prop(
            func_proto_id,
            "toString",
            Value::Builtin(b("Function", "toString")),
        );
        self.set_prop(func_proto_id, "__call__", Value::Builtin(b("Function", "prototypeCall")));
        let func_id = self.alloc_object();
        self.set_prop(func_id, "prototype", Value::Object(func_proto_id));
        self.set_prop(func_id, "__call__", Value::Builtin(b("Global", "Function")));
        // Function.prototype is itself a function: its `name` is "" and its `length` is 0,
        // both read-only and configurable (so feature checks see them as own properties).
        self.set_prop(func_proto_id, "length", Value::Int(0));
        self.set_prop(func_proto_id, "name", Value::String(JsStr::from(String::new())));
        self.set_own_property_attrs(func_proto_id, "name", super::property_map::attr::CONFIGURABLE);
        self.set_own_property_attrs(func_proto_id, "length", super::property_map::attr::CONFIGURABLE);
        self.set_prop(func_proto_id, "constructor", Value::Object(func_id));
        self.set_own_property_attrs(func_proto_id, "constructor", super::property_map::attr::WRITABLE | super::property_map::attr::CONFIGURABLE);
        self.set_prop(global_id, "Function", Value::Object(func_id));
        self.define_own_data(func_proto_id, "Symbol.hasInstance", Value::Builtin(b("Function", "[Symbol.hasInstance]")), 0);
        super::property_map::clear_has_instance();
        let thrower = Value::Builtin(b("Function", "restrictedProperty"));
        for key in ["caller", "arguments"] {
            self.define_js_accessor(func_proto_id, key, Some(thrower.clone()), Some(thrower.clone()));
            self.set_own_property_attrs(func_proto_id, key, super::property_map::attr::CONFIGURABLE);
        }
        for constructor_name in [
            "Object",
            "Array",
            "String",
            "Number",
            "Error",
            "ReferenceError",
            "TypeError",
            "RangeError",
            "SyntaxError",
            "URIError",
            "EvalError",
            "AggregateError",
            "RegExp",
            "Date",
            "Function",
            "Promise",
            "Map",
            "Set",
            "WeakMap",
            "WeakSet",
            "Proxy",
            "Symbol",
            "Boolean",
        ] {
            if let Value::Object(ctor_id) = self.get_prop(global_id, constructor_name) {
                self.set_prototype(ctor_id, Some(func_proto_id));
            }
        }
        // `new Promise(executor)` runs through `__call__`; promise values
        // find `then`/`catch`/`finally` directly (`props`) and here.
        let promise_id = self.alloc_object();
        let promise_proto_id = self.alloc_object();
        self.set_prop(promise_id, "__call__", Value::Builtin(b("Promise", "constructor")));
        self.set_prop(promise_id, "prototype", Value::Object(promise_proto_id));
        self.set_prop(promise_proto_id, "constructor", Value::Object(promise_id));
        self.define_own_data(promise_proto_id, "Symbol.toStringTag", Value::String(JsStr::from("Promise")), super::property_map::attr::CONFIGURABLE);
        for (name, builtin) in [
            ("resolve", "resolve_static"),
            ("reject", "reject_static"),
            ("all", "all"),
            ("allSettled", "allSettled"),
            ("race", "race"),
            ("any", "any"),
            ("withResolvers", "withResolvers"),
        ] {
            self.set_prop(promise_id, name, Value::Builtin(b("Promise", builtin)));
        }
        for name in ["then", "catch", "finally"] {
            self.set_prop(promise_proto_id, name, Value::Builtin(b("Promise", name)));
        }
        self.set_prop(global_id, "Promise", Value::Object(promise_id));
        self.set_prop(global_id, "isNaN", Value::Builtin(b("Global", "isNaN")));
        self.set_prop(
            global_id,
            "isFinite",
            Value::Builtin(b("Global", "isFinite")),
        );
        let reflect_id = self.alloc_object();
        self.define_own_data(reflect_id, "Symbol.toStringTag", Value::String(JsStr::from("Reflect".to_string())), super::property_map::attr::CONFIGURABLE);
        self.set_prop(reflect_id, "get", Value::Builtin(b("Reflect", "get")));
        self.set_prop(reflect_id, "set", Value::Builtin(b("Reflect", "set")));
        self.set_prop(reflect_id, "apply", Value::Builtin(b("Reflect", "apply")));
        self.set_prop(
            reflect_id,
            "construct",
            Value::Builtin(b("Reflect", "construct")),
        );
        self.set_prop(
            reflect_id,
            "defineProperty",
            Value::Builtin(b("Reflect", "defineProperty")),
        );
        self.set_prop(
            reflect_id,
            "getOwnPropertyDescriptor",
            Value::Builtin(b("Reflect", "getOwnPropertyDescriptor")),
        );
        self.set_prop(reflect_id, "has", Value::Builtin(b("Reflect", "has")));
        for name in ["ownKeys", "getPrototypeOf", "isExtensible", "preventExtensions"] {
            self.set_prop(reflect_id, name, Value::Builtin(b("Reflect", name)));
        }
        self.set_prop(reflect_id, "setPrototypeOf", Value::Builtin(b("Reflect", "setPrototypeOf")));
        self.set_prop(
            reflect_id,
            "deleteProperty",
            Value::Builtin(b("Reflect", "deleteProperty")),
        );
        self.set_prop(global_id, "Reflect", Value::Object(reflect_id));
        for (name, method_names) in [("WeakRef", &["deref"][..]), ("FinalizationRegistry", &["register", "unregister"][..])] {
            let ctor_id = self.alloc_object();
            let proto_id = self.alloc_object();
            self.define_own_data(proto_id, "Symbol.toStringTag", Value::String(JsStr::from(name)), super::property_map::attr::CONFIGURABLE);
            self.set_prop(ctor_id, "__call__", Value::Builtin(b(name, "constructor")));
            self.set_prop(ctor_id, "prototype", Value::Object(proto_id));
            self.set_prop(proto_id, "constructor", Value::Object(ctor_id));
            for method in method_names {
                self.set_prop(proto_id, method, Value::Builtin(b(name, method)));
            }
            self.set_prop(global_id, name, Value::Object(ctor_id));
        }
        let temporal_id = self.alloc_object();
        self.define_own_data(global_id, "Temporal", Value::Object(temporal_id), super::property_map::attr::HIDDEN);
        self.realm.temporal.namespace = Some(temporal_id);
        self.realm.temporal.pending = true;
        self.ask_host_for_names(temporal_id);
        let proxy_id = self.alloc_object();
        self.set_prop(proxy_id, "__call__", Value::Builtin(b("Proxy", "create")));
        self.set_prop(proxy_id, "revocable", Value::Builtin(b("Proxy", "revocable")));
        self.define_own_data(proxy_id, "length", Value::Int(2), super::property_map::attr::CONFIGURABLE);
        self.define_own_data(global_id, "Proxy", Value::Object(proxy_id), super::property_map::attr::HIDDEN);

        let bigint_id = self.alloc_object();
        let bigint_proto_id = self.alloc_object();
        self.set_prop(bigint_id, "__call__", Value::Builtin(b("Global", "BigInt")));
        self.set_prop(bigint_id, "prototype", Value::Object(bigint_proto_id));
        self.set_prop(bigint_proto_id, "constructor", Value::Object(bigint_id));
        self.define_own_data(bigint_proto_id, "Symbol.toStringTag", Value::String(JsStr::from("BigInt".to_string())), super::property_map::attr::CONFIGURABLE);
        self.set_prop(bigint_id, "asIntN", Value::Builtin(b("BigInt", "asIntN")));
        self.set_prop(bigint_id, "asUintN", Value::Builtin(b("BigInt", "asUintN")));
        self.set_prop(bigint_proto_id, "toString", Value::Builtin(b("BigInt", "toString")));
        self.set_prop(bigint_proto_id, "toLocaleString", Value::Builtin(b("BigInt", "toLocaleString")));
        self.set_prop(bigint_proto_id, "valueOf", Value::Builtin(b("BigInt", "valueOf")));
        self.set_prop(global_id, "BigInt", Value::Object(bigint_id));
        self.set_prop(
            global_id,
            "SharedArrayBuffer",
            Value::Builtin(b("Global", "SharedArrayBuffer")),
        );

        let iterator_id = self.alloc_object();
        self.set_prop(iterator_id, "__call__", Value::Builtin(b("Iterator", "constructor")));
        self.set_prop(iterator_id, "from", Value::Builtin(b("Iterator", "from")));
        self.set_prop(iterator_id, "concat", Value::Builtin(b("Iterator", "concat")));
        self.set_prop(iterator_id, "name", Value::String(JsStr::from("Iterator".to_string())));
        self.define_own_data(iterator_id, "length", Value::Int(0), super::property_map::attr::CONFIGURABLE);
        let iterator_proto_id = self.alloc_object();
        for helper_name in [
            "map", "filter", "take", "drop", "flatMap", "reduce", "toArray", "forEach", "some",
            "every", "find", "includes",
        ] {
            self.set_prop(iterator_proto_id, helper_name, Value::Builtin(b("Iterator", helper_name)));
        }
        self.set_prop(
            iterator_proto_id,
            "Symbol.iterator",
            Value::Builtin(b("Iterator", "prototypeIterator")),
        );
        self.set_prop(
            iterator_proto_id,
            "Symbol.dispose",
            Value::Builtin(b("Iterator", "prototypeDispose")),
        );
        self.define_js_accessor(
            iterator_proto_id,
            "Symbol.toStringTag",
            Some(Value::Builtin(b("Iterator", "prototypeToStringTagGet"))),
            Some(Value::Builtin(b("Iterator", "prototypeToStringTagSet"))),
        );
        self.set_own_property_attrs(iterator_proto_id, "Symbol.toStringTag", super::property_map::attr::CONFIGURABLE);
        self.define_js_accessor(
            iterator_proto_id,
            "constructor",
            Some(Value::Builtin(b("Iterator", "prototypeConstructorGet"))),
            Some(Value::Builtin(b("Iterator", "prototypeConstructorSet"))),
        );
        self.set_own_property_attrs(iterator_proto_id, "constructor", super::property_map::attr::CONFIGURABLE);
        self.define_own_data(iterator_id, "prototype", Value::Object(iterator_proto_id), 0);
        // Built-in iterator objects and generator objects inherit %Iterator.prototype%.
        for (index, (tag, next)) in builtins::iterator::IteratorKind::ALL.into_iter().enumerate() {
            let id = self.alloc_object_with_prototype(Some(iterator_proto_id));
            self.set_prop(id, "next", Value::Builtin(b("Iterator", next)));
            self.define_own_data(id, "Symbol.toStringTag", Value::String(JsStr::from(tag)), super::property_map::attr::CONFIGURABLE);
            self.realm.iterator_prototypes[index] = Some(id);
        }
        self.bootstrap_special_functions(iterator_proto_id);
        self.set_prop(global_id, "Iterator", Value::Object(iterator_id));

        let atomics_id = self.alloc_object();
        for method_name in [
            "add",
            "and",
            "compareExchange",
            "exchange",
            "isLockFree",
            "load",
            "or",
            "store",
            "sub",
            "wait",
            "waitAsync",
            "notify",
            "xor",
        ] {
            self.set_prop(atomics_id, method_name, Value::Builtin(b("Atomics", "op")));
        }
        self.set_prop(global_id, "Atomics", Value::Object(atomics_id));

        for constructor_name in [
            "Object",
            "Array",
            "String",
            "Number",
            "Error",
            "ReferenceError",
            "TypeError",
            "RangeError",
            "SyntaxError",
            "URIError",
            "EvalError",
            "AggregateError",
            "RegExp",
            "Date",
            "Function",
            "Promise",
            "Map",
            "Set",
            "WeakMap",
            "WeakSet",
            "Proxy",
            "Symbol",
            "Iterator",
            "BigInt",
            "WeakRef",
            "FinalizationRegistry",
        ] {
            if let Value::Object(ctor_id) = self.get_prop(global_id, constructor_name) {
                self.set_prototype(ctor_id, Some(func_proto_id));
            }
        }
        if let Value::Object(error) = self.get_prop(global_id, "Error") {
            for name in ["ReferenceError", "TypeError", "RangeError", "SyntaxError", "URIError", "EvalError", "AggregateError"] {
                if let Value::Object(constructor) = self.get_prop(global_id, name) {
                    self.set_prototype(constructor, Some(error));
                }
            }
        }
    }

    /// `ArrayBuffer`, `DataView` and one constructor per typed array kind,
    /// each with its own prototype inheriting `%TypedArray%.prototype`.
    fn init_typed_arrays(&mut self, global_id: usize) {
        use super::buffers::ElementKind;
        let typed_proto = self.realm.typed_array_prototype_id;
        if let Some(proto) = typed_proto {
            for (name, method) in [
                ("subarray", "subarray"),
                ("at", "at"),
                ("values", "values"),
                ("keys", "keys"),
                ("entries", "entries"),
                ("Symbol.iterator", "values"),
            ] {
                self.set_prop(proto, name, Value::Builtin(b("TypedArray", method)));
            }
            for (name, getter) in [("buffer", "ta_buffer"), ("byteLength", "ta_byte_length"), ("byteOffset", "ta_byte_offset"), ("length", "ta_length"), ("Symbol.toStringTag", "ta_to_string_tag")] {
                self.define_js_accessor(proto, name, Some(Value::Builtin(b("TypedArray", getter))), Some(Value::Undefined));
            }
        }
        for kind in ElementKind::ALL {
            let proto = self.alloc_object_with_prototype(typed_proto);
            // Each constructor inherits %TypedArray%, as `Object.getPrototypeOf(Int8Array)` shows.
            let ctor = self.alloc_object_with_prototype(self.realm.typed_array_constructor_id);
            self.set_prop(ctor, "__call__", Value::Builtin(b("TypedArray", kind.name())));
            self.define_own_data(ctor, "length", Value::Int(3), super::property_map::attr::CONFIGURABLE);
            self.define_own_data(ctor, "prototype", Value::Object(proto), 0);
            self.define_own_data(ctor, "BYTES_PER_ELEMENT", Value::Int(kind.size() as i32), 0);
            self.define_own_data(ctor, "name", Value::String(JsStr::from(kind.name().to_string())), super::property_map::attr::CONFIGURABLE);
            self.set_prop(proto, "constructor", Value::Object(ctor));
            self.define_own_data(proto, "BYTES_PER_ELEMENT", Value::Int(kind.size() as i32), 0);
            self.set_typed_prototype(kind, proto);
            self.set_prop(global_id, kind.name(), Value::Object(ctor));
        }
        let buffer_proto = self.alloc_object();
        for (name, getter) in [("byteLength", "ab_byte_length"), ("maxByteLength", "ab_max_byte_length"), ("resizable", "ab_resizable"), ("detached", "ab_detached")] {
            self.define_js_accessor(buffer_proto, name, Some(Value::Builtin(b("TypedArray", getter))), Some(Value::Undefined));
        }
        self.define_own_data(buffer_proto, "Symbol.toStringTag", Value::String(JsStr::from("ArrayBuffer".to_string())), super::property_map::attr::CONFIGURABLE);
        self.realm.array_buffer_prototype_id = Some(buffer_proto);
        let buffer_ctor = self.alloc_object();
        self.set_prop(buffer_ctor, "__call__", Value::Builtin(b("TypedArray", "ArrayBuffer")));
        self.set_prop(buffer_ctor, "prototype", Value::Object(buffer_proto));
        self.set_prop(buffer_ctor, "isView", Value::Builtin(b("TypedArray", "isView")));
        self.set_prop(buffer_proto, "constructor", Value::Object(buffer_ctor));
        self.set_prop(global_id, "ArrayBuffer", Value::Object(buffer_ctor));
        let view_proto = self.alloc_object();
        for (name, getter) in [("buffer", "dv_buffer"), ("byteLength", "dv_byte_length"), ("byteOffset", "dv_byte_offset")] {
            self.define_js_accessor(view_proto, name, Some(Value::Builtin(b("TypedArray", getter))), Some(Value::Undefined));
        }
        self.define_own_data(view_proto, "Symbol.toStringTag", Value::String(JsStr::from("DataView".to_string())), super::property_map::attr::CONFIGURABLE);
        for kind in ["Int8", "Uint8", "Int16", "Uint16", "Int32", "Uint32", "Float16", "Float32", "Float64", "BigInt64", "BigUint64"] {
            self.set_prop(view_proto, &format!("get{kind}"), Value::Builtin(b("TypedArray", &format!("get{kind}"))));
            self.set_prop(view_proto, &format!("set{kind}"), Value::Builtin(b("TypedArray", &format!("set{kind}"))));
        }
        self.realm.data_view_prototype_id = Some(view_proto);
        let view_ctor = self.alloc_object();
        self.set_prop(view_ctor, "__call__", Value::Builtin(b("TypedArray", "DataView")));
        self.set_prop(view_ctor, "prototype", Value::Object(view_proto));
        self.set_prop(view_proto, "constructor", Value::Object(view_ctor));
        self.set_prop(global_id, "DataView", Value::Object(view_ctor));
    }

    /// Sorts the builtins installed so far into plain functions and methods.
    /// A builtin is a plain function when it hangs off the global object or
    /// a global namespace or constructor, and nowhere else: methods live on
    /// prototypes and receive their receiver as the first argument.
    /// `Symbol.species` on the constructors that have it: a getter that returns its receiver.
    pub(super) fn add_species(&mut self) {
        let named = ["Array", "Map", "Set", "Promise", "RegExp", "ArrayBuffer"].map(|name| self.get_global(name));
        let typed = self.typed_array_constructor_value();
        for constructor in named.into_iter().chain([typed]) {
            if let Value::Object(id) = constructor {
                self.define_js_accessor(id, "Symbol.species", Some(Value::Builtin(b("Symbol", "species"))), Some(Value::Undefined));
                self.set_own_property_attrs(id, "Symbol.species", super::property_map::attr::CONFIGURABLE);
            }
        }
    }

    /// Built-in constructors are objects with a call slot; their `length` is an own, configurable property.
    fn give_constructors_length(&mut self) {
        let missing: Vec<(usize, u32)> = (self.realm.first_object..self.objects.len())
            .filter_map(|id| match self.get_prop(id, "__call__") {
                Value::Builtin(call) if self.own_property_attrs(id, "length").is_none() && self.own_property_attrs(id, "prototype").is_some() => Some((id, call)),
                _ => None,
            })
            .collect();
        for (id, call) in missing {
            self.define_own_data(id, "length", Value::Int(builtins::length(call)), super::property_map::attr::CONFIGURABLE);
        }
    }

    /// `length` and `name` come first among the own keys of a built-in constructor.
    pub(super) fn order_constructor_keys(&mut self) {
        let global = self.realm.global_object_id;
        let constructors: Vec<usize> = match self.objects.get(global) {
            Some(object) => object.props.values().filter_map(|value| value.as_object_id()).collect(),
            None => Vec::new(),
        };
        for id in constructors {
            if self.object_has_own_property(id, "__call__")
                && let Some(object) = self.objects.get_mut(id)
            {
                object.props.promote(&["length", "name"]);
            }
        }
    }

    pub(super) fn classify_builtins(&mut self) {
        self.hide_builtin_methods();
        if let Some(&Value::Object(proto)) = self.get_prop(self.realm.global_object_id, "Function").as_object_id().map(|f| self.get_prop(f, "prototype")).as_ref() {
            self.set_own_property_attrs(proto, "Symbol.hasInstance", 0);
        }
        self.give_constructors_length();
        if self.realm.number != 0 {
            return;
        }
        use crate::fast_hash::HashSet;
        let global = self.realm.global_object_id;
        let mut namespaces: HashSet<usize> = HashSet::default();
        let mut statics: HashSet<u32> = HashSet::default();
        if let Some(object) = self.objects.get(global) {
            for value in object.props.values() {
                match value {
                    Value::Builtin(id) => {
                        statics.insert(*id);
                    }
                    Value::Object(id) => {
                        namespaces.insert(*id);
                    }
                    _ => {}
                }
            }
        }
        for namespace in &namespaces {
            if let Some(object) = self.objects.get(*namespace) {
                for (key, value) in &object.props {
                    // Legacy `RegExp.$1`-style getters read their receiver.
                    if let Value::Builtin(id) = value
                        && key != "__call__"
                        && !builtins::name(*id).starts_with("legacy_get_")
                    {
                        statics.insert(*id);
                    }
                }
            }
        }
        let mut methods: HashSet<u32> = HashSet::default();
        for (id, object) in self.objects.iter().enumerate() {
            if id == global || namespaces.contains(&id) {
                continue;
            }
            for value in object.props.values() {
                if let Value::Builtin(builtin) = value {
                    methods.insert(*builtin);
                }
            }
        }
        // Constructors whose call hook takes the arguments alone, as their
        // direct calls (`String(x)`, `new Date(0)`) compile to.
        let receiverless_hooks: HashSet<u32> =
            [
                ("Type", "String"),
                ("Type", "Number"),
                ("Type", "Boolean"),
                ("Type", "Error"),
                ("Error", "ReferenceError"),
                ("Error", "TypeError"),
                ("Error", "RangeError"),
                ("Error", "SyntaxError"),
                ("Error", "URIError"),
                ("Error", "EvalError"),
                ("Global", "Function"),
                ("Global", "GeneratorFunction"),
                ("Global", "AsyncGeneratorFunction"),
                ("Global", "AsyncFunction"),
                ("Object", "toObject"),
                ("RegExp", "create"),
                ("Date", "create"),
                ("Symbol", "create"),
                ("Error", "AggregateError"),
                ("Promise", "constructor"),
                ("Proxy", "create"),
                ("Map", "create"),
                ("WeakRef", "constructor"),
                ("FinalizationRegistry", "constructor"),
                ("Set", "create"),
                ("WeakMap", "create"),
                ("WeakSet", "create"),
                ("TypedArray", "Int8Array"),
                ("TypedArray", "Uint8Array"),
                ("TypedArray", "Uint8ClampedArray"),
                ("TypedArray", "Int16Array"),
                ("TypedArray", "Uint16Array"),
                ("TypedArray", "Int32Array"),
                ("TypedArray", "Uint32Array"),
                ("TypedArray", "Float16Array"),
                ("TypedArray", "Float32Array"),
                ("TypedArray", "Float64Array"),
                ("TypedArray", "BigInt64Array"),
                ("TypedArray", "BigUint64Array"),
                ("TypedArray", "ArrayBuffer"),
                ("TypedArray", "DataView"),
            ]
            .iter()
                .filter_map(|(category, name)| builtins::resolve(category, name))
                .collect();
        for namespace in &namespaces {
            if let Some(Value::Builtin(id)) = self.objects.get(*namespace).and_then(|o| o.props.get("__call__")) {
                if receiverless_hooks.contains(id) {
                    statics.insert(*id);
                } else {
                    methods.insert(*id);
                }
            }
        }
        self.static_builtins = vec![false; builtins::MAX_BUILTIN_ID + 1];
        for id in statics.difference(&methods).copied().chain(receiverless_hooks) {
            self.static_builtins[builtins::local(id)] = !builtins::generic::takes_constructor(builtins::local(id));
        }
        for name in ["performThen", "isPromise"] {
            self.static_builtins[builtins::local(b("Promise", name))] = true;
        }
        self.static_builtins[builtins::local(b("Iterator", "matches"))] = true;
        for name in ["open", "isRealm", "keep", "wrapperOf", "importer", "describe", "evaluate"] {
            self.static_builtins[builtins::local(b("ShadowRealm", name))] = true;
        }
        for name in ["strictSet", "defineTrapped", "homeOf", "isForeignArray"] {
            self.static_builtins[builtins::local(b("Proxy", name))] = true;
        }
        self.static_builtins[builtins::local(b("ArrayNative", "group"))] = true;
        for name in ["sort", "join"] {
            self.static_builtins[builtins::local(b("ArrayNative", name))] = false;
        }
        let global = self.realm.global_object_id;
        let mut method_builtins = HashSet::default();
        for (id, object) in self.objects.iter().enumerate() {
            if id == global || namespaces.contains(&id) {
                continue;
            }
            for value in object.props.values() {
                if let Value::Builtin(builtin) = value {
                    method_builtins.insert(*builtin);
                }
            }
        }
        self.method_builtins = method_builtins;
    }

    /// Whether `id` is a method of some object: a nullish receiver for it is a TypeError.
    pub fn builtin_is_method(&self, id: u32) -> bool {
        self.method_builtins.contains(&builtins::plain(id))
    }

    /// The spec-exact version of a builtin, once `realm/generic.js` has run.
    pub(crate) fn generic_builtin(&self, name: &str) -> Option<Value> {
        match self.get_prop(self.realm.generic_builtins_id?, name) {
            Value::Undefined => None,
            found => Some(found),
        }
    }

    /// How many own data properties an object has, internal ones included.
    pub(crate) fn own_property_total(&self, object: usize) -> usize {
        self.objects.get(object).map_or(0, |found| found.props.len())
    }

    /// The RegExp prototype, once bootstrapped.
    pub fn regexp_prototype_id(&self) -> Option<usize> {
        self.realm.regexp_prototype_id
    }

    /// Whether a call of this builtin as a value passes `this` first.
    #[inline]
    pub fn builtin_takes_receiver(&self, id: u32) -> bool {
        !self.static_builtins.get(builtins::local(id)).copied().unwrap_or(false)
    }

    pub fn init_compat_globals(&mut self) {
        let global_id = self.realm.global_object_id;
        let require_builtin = builtins::resolve("Compat", "require").expect("Compat.require");
        self.set_prop(global_id, "require", Value::Builtin(require_builtin));
        let process_id = self.alloc_object();
        let env_id = self.alloc_object();
        self.set_prop(process_id, "env", Value::Object(env_id));
        self.set_prop(global_id, "process", Value::Object(process_id));
        self.set_prop(global_id, "global", Value::Object(global_id));
        self.set_prop(global_id, "self", Value::Object(global_id));
        let exports_id = self.alloc_object();
        let module_id = self.alloc_object();
        self.set_prop(module_id, "exports", Value::Object(exports_id));
        self.set_prop(global_id, "module", Value::Object(module_id));
        self.set_prop(global_id, "exports", Value::Object(exports_id));
        self.set_prop(global_id, "__dirname", Value::String(JsStr::from(".".to_string())));
        self.set_prop(
            global_id,
            "__filename",
            Value::String(JsStr::from("script.js".to_string())),
        );
    }

    pub fn init_test262_globals(&mut self) {
        let global_id = self.realm.global_object_id;
        let dollar262_id = self.alloc_object();
        let is_html_dda_id = self.is_html_dda_object_id.unwrap_or_else(|| self.alloc_object());
        self.is_html_dda_object_id = Some(is_html_dda_id);
        self.set_prop(dollar262_id, "IsHTMLDDA", Value::Object(is_html_dda_id));
        self.set_prop(dollar262_id, "global", Value::Object(global_id));
        self.set_prop(
            dollar262_id,
            "createRealm",
            Value::Builtin(b("$262", "createRealm")),
        );
        self.set_prop(
            dollar262_id,
            "evalScript",
            Value::Builtin(b("$262", "evalScript")),
        );
        self.set_prop(dollar262_id, "gc", Value::Builtin(b("$262", "gc")));
        self.set_prop(
            dollar262_id,
            "detachArrayBuffer",
            Value::Builtin(b("$262", "detachArrayBuffer")),
        );
        let agent = crate::runtime::builtins::agent::make_agent_object(self, true);
        self.set_prop(dollar262_id, "agent", Value::Object(agent));
        self.set_prop(global_id, "$262", Value::Object(dollar262_id));
        self.set_prop(global_id, "global", Value::Object(global_id));
        self.set_prop(global_id, "timeout", Value::Builtin(b("Host", "timeout")));
        let intl_id = self.alloc_object();
        self.set_prop(global_id, "Intl", Value::Object(intl_id));
        self.set_prop(global_id, "testResult", Value::Undefined);
    }
}

impl Heap {
    /// Gives each global constructor object its `name` (`Map`, `Promise`, ...):
    /// they are objects with a `__call__` builtin, so nothing else names them.
    pub(super) fn name_global_constructors(&mut self) {
        let global = self.realm.global_object_id;
        let names: Vec<(String, usize)> = match self.objects.get(global) {
            Some(object) => object
                .props
                .iter()
                .filter_map(|(key, value)| match value {
                    Value::Object(id) if key.chars().next().is_some_and(|c| c.is_ascii_uppercase()) => Some((key.to_string(), *id)),
                    _ => None,
                })
                .collect(),
            None => Vec::new(),
        };
        for (name, id) in names {
            if self.object_has_own_property(id, "name") {
                self.set_own_property_attrs(id, "name", super::property_map::attr::CONFIGURABLE);
                continue;
            }
            if !self.object_has_own_property(id, "__call__") {
                continue;
            }
            self.define_own_data(id, "name", Value::String(JsStr::from(name)), super::property_map::attr::CONFIGURABLE);
        }
    }
}

impl Heap {
    /// Records the object-valued globals as they stand after bootstrap (see `intrinsics`).
    pub(super) fn snapshot_intrinsics(&mut self) {
        let global = self.realm.global_object_id;
        let entries: Vec<(String, usize)> = match self.objects.get(global) {
            Some(object) => object
                .props
                .iter()
                .filter_map(|(key, value)| match value {
                    Value::Object(id) => Some((key.to_string(), *id)),
                    _ => None,
                })
                .collect(),
            None => Vec::new(),
        };
        self.realm.intrinsics.extend(entries);
        // A built-in constructor's `prototype` is neither writable, enumerable nor configurable.
        let constructors: Vec<usize> = self.realm.intrinsics.values().copied().collect();
        for id in constructors {
            if self.object_has_own_property(id, "prototype") {
                self.set_own_property_attrs(id, "prototype", 0);
                if let Value::Object(prototype) = self.get_prop(id, "prototype")
                    && !self.object_has_own_property(prototype, "constructor")
                {
                    self.set_prop(prototype, "constructor", Value::Object(id));
                    self.set_own_property_attrs(prototype, "constructor", super::property_map::attr::WRITABLE | super::property_map::attr::CONFIGURABLE);
                }
            }
        }
        self.hide_builtin_keys();
    }

    /// The prototypes and constructors of generator, async generator and async functions, which
    /// no global names.
    fn bootstrap_special_functions(&mut self, iterator_prototype: usize) {
        use super::property_map::attr::{CONFIGURABLE, WRITABLE};
        let function = self.get_prop(self.realm.global_object_id, "Function").as_object_id();
        let function_prototype = function.and_then(|id| self.get_prop(id, "prototype").as_object_id());
        let async_iterator_prototype = self.alloc_object();
        self.define_own_data(async_iterator_prototype, "Symbol.asyncIterator", Value::Builtin(b("Generator", "self")), CONFIGURABLE | WRITABLE);
        let kinds = [
            ("GeneratorFunction", Some(("Generator", iterator_prototype))),
            ("AsyncGeneratorFunction", Some(("AsyncGenerator", async_iterator_prototype))),
            ("AsyncFunction", None),
        ];
        for (kind, (name, makes)) in kinds.into_iter().enumerate() {
            let prototype = self.alloc_object_with_prototype(function_prototype);
            let constructor = self.alloc_object_with_prototype(function);
            self.set_prop(constructor, "__call__", Value::Builtin(b("Global", name)));
            self.define_own_data(constructor, "name", Value::String(JsStr::from(name)), CONFIGURABLE);
            self.define_own_data(constructor, "length", Value::Int(1), CONFIGURABLE);
            self.define_own_data(constructor, "prototype", Value::Object(prototype), 0);
            self.define_own_data(prototype, "constructor", Value::Object(constructor), CONFIGURABLE);
            self.define_own_data(prototype, "Symbol.toStringTag", Value::String(JsStr::from(name)), CONFIGURABLE);
            self.realm.special_functions[kind] = Some(prototype);
            let Some((tag, parent)) = makes else { continue };
            let made = self.alloc_object_with_prototype(Some(parent));
            for method in ["next", "return", "throw"] {
                self.define_own_data(made, method, Value::Builtin(b(tag, method)), CONFIGURABLE | WRITABLE);
            }
            self.define_own_data(made, "constructor", Value::Object(prototype), CONFIGURABLE);
            self.define_own_data(made, "Symbol.toStringTag", Value::String(JsStr::from(tag)), CONFIGURABLE);
            self.define_own_data(prototype, "prototype", Value::Object(made), CONFIGURABLE);
            self.realm.generator_prototypes[kind] = Some(made);
        }
    }

    /// No property of a built-in object is enumerable.
    fn hide_builtin_keys(&mut self) {
        use super::property_map::attr;
        let mut objects: Vec<usize> = self.realm.intrinsics.values().copied().filter(|&id| id != self.realm.global_object_id).collect();
        let prototypes: Vec<usize> = objects.iter().filter_map(|&id| self.get_prop(id, "prototype").as_object_id()).collect();
        objects.extend(prototypes);
        objects.extend([self.realm.typed_array_prototype_id, self.realm.typed_array_constructor_id].into_iter().flatten());
        objects.extend(self.realm.generator_prototypes.into_iter().chain(self.realm.special_functions).flatten());
        for id in objects {
            let data = self.objects.get(id).into_iter().flat_map(|object| object.props.keys());
            let accessors = self.js_accessors.get(&id).into_iter().flat_map(|keys| keys.keys());
            let keys: Vec<String> = data.chain(accessors.map(String::as_str)).map(str::to_string).collect();
            for key in keys {
                if let Some(attrs) = self.own_property_attrs(id, &key)
                    && attrs & attr::ENUMERABLE != 0
                {
                    self.set_own_property_attrs(id, &key, attrs & !attr::ENUMERABLE);
                }
            }
        }
    }

    /// Keeps a script text alive, so its address stays unique while frames name it.
    pub(crate) fn keep_script_text(&mut self, text: std::rc::Rc<str>) {
        self.script_texts.push(text);
    }

    /// The built-in global `name` as bootstrap made it, whatever a script has since done
    /// to the global binding. `undefined` for a name that is not a built-in object.
    pub(crate) fn set_intrinsic(&mut self, name: &str, id: usize) {
        self.realm.intrinsics.insert(name.to_string(), id);
    }

    pub fn intrinsic(&self, name: &str) -> Value {
        self.realm.intrinsics.get(name).map(|&id| Value::Object(id)).unwrap_or(Value::Undefined)
    }
}
