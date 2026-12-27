mod error;

use crate::backend::translate_to_lamina_ir;
use crate::diagnostics::Diagnostic;
use crate::diagnostics::ErrorCode;
use crate::frontend::{Lexer, Parser, check_early_errors};
use crate::host::{CliHost, HostHooks, with_host};
use crate::ir::{disassemble_compiled, lower_script_with_globals};
use crate::runtime::Value;
use crate::vm::{Completion, Program};
use std::sync::atomic::AtomicBool;

pub use error::DriverError;

pub struct Driver;

impl Driver {
    pub fn tokens(source: &str) -> Vec<crate::frontend::Token> {
        let mut lexer = Lexer::new(source.to_string());
        lexer.tokenize()
    }

    pub fn ast(source: &str) -> Result<crate::frontend::Script, DriverError> {
        Self::checked(source, Parser::new(source))
    }

    /// The tree of a script whose functions inside `depth` others are read when they are called.
    pub fn ast_later(source: &str, depth: u32) -> Result<crate::frontend::Script, DriverError> {
        Self::checked(source, Parser::new(source).later_from(depth))
    }

    fn checked(source: &str, mut parser: Parser) -> Result<crate::frontend::Script, DriverError> {
        let script = parser.parse().map_err(|error| DriverError::Parse {
            error,
            source: Some(source.to_string()),
        })?;
        if let Err(early) = check_early_errors(&script) {
            return Err(DriverError::Diagnostic {
                diagnostics: early.into_iter().map(|e| e.to_diagnostic()).collect(),
                source: Some(source.to_string()),
            });
        }
        Ok(script)
    }

    pub fn hir(source: &str) -> Result<String, DriverError> {
        translate_to_lamina_ir(source).map_err(DriverError::Backend)
    }

    pub fn bc(source: &str) -> Result<String, DriverError> {
        let script = Self::ast(source)?;
        let compiled = crate::ir::compile_script(&script)?;
        let out = disassemble_compiled(&compiled);
        if out.is_empty() {
            return Err(DriverError::Diagnostic {
                diagnostics: vec![Diagnostic::error(
                    ErrorCode::BcNoFunction,
                    "no function to compile",
                    None,
                )],
                source: Some(source.to_string()),
            });
        }
        Ok(out)
    }

    pub fn ir(source: &str) -> Result<String, DriverError> {
        translate_to_lamina_ir(source).map_err(DriverError::Backend)
    }

    pub fn run(source: &str) -> Result<i64, DriverError> {
        Self::run_with_trace(source, false)
    }

    pub fn run_with_trace(source: &str, trace: bool) -> Result<i64, DriverError> {
        let host = CliHost;
        Self::run_with_host(&host, source, trace, false, false)
    }

    pub fn run_with_jit(source: &str, trace: bool) -> Result<i64, DriverError> {
        let host = CliHost;
        Self::run_with_host(&host, source, trace, true, false)
    }

    pub fn run_with_host_and_jit_stats<H: HostHooks + 'static>(
        host: &H,
        source: &str,
        trace: bool,
        enable_jit: bool,
        compat_mode: bool,
    ) -> Result<i64, DriverError> {
        with_host(host, || {
            Self::run_with_host_and_limit_inner(
                source,
                trace,
                None,
                enable_jit,
                true,
                false,
                false,
                compat_mode,
                None,
            )
            .map(|v| v.to_i64())
        })
    }

    /// Run with custom host. Use for browser embedding (provide HostHooks impl).
    /// compat_mode: when true, adds Node-like stubs (require, process).
    pub fn run_with_host<H: HostHooks + 'static>(
        host: &H,
        source: &str,
        trace: bool,
        enable_jit: bool,
        compat_mode: bool,
    ) -> Result<i64, DriverError> {
        with_host(host, || {
            Self::run_with_host_inner(source, trace, enable_jit, compat_mode)
        })
    }

    /// Run with cancellation flag. When cancel is set, execution stops.
    /// Use for test262 with wall-clock timeout and infinite loop detection.
    pub fn run_with_step_limit_and_cancel(
        source: &str,
        step_limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<i64, DriverError> {
        let host = CliHost;
        with_host(&host, || {
            Self::run_with_host_and_limit_inner(
                source,
                false,
                cancel,
                false,
                false,
                true,
                true,
                false,
                Some(step_limit),
            )
            .map(|v| v.to_i64())
        })
    }

    /// Run with wall-clock timeout via cancel.
    /// When enable_infinite_loop_detection is true, cycle detection stops runaway loops (e.g. test262).
    /// When test262_mode is true, init test262 globals ($262, etc).
    pub fn run_with_timeout_and_cancel(
        source: &str,
        cancel: Option<&AtomicBool>,
        enable_infinite_loop_detection: bool,
        test262_mode: bool,
    ) -> Result<i64, DriverError> {
        Self::run_with_host_timeout_and_cancel(&CliHost, source, cancel, enable_infinite_loop_detection, test262_mode)
    }

    /// As `run_with_timeout_and_cancel`, with `host` receiving output.
    pub fn run_with_host_timeout_and_cancel<H: HostHooks + 'static>(
        host: &H,
        source: &str,
        cancel: Option<&AtomicBool>,
        enable_infinite_loop_detection: bool,
        test262_mode: bool,
    ) -> Result<i64, DriverError> {
        with_host(host, || {
            Self::run_with_host_and_limit_inner(
                source,
                false,
                cancel,
                false,
                false,
                enable_infinite_loop_detection,
                test262_mode,
                false,
                None,
            )
            .map(|v| v.to_i64())
        })
    }

    fn run_with_host_inner(
        source: &str,
        trace: bool,
        enable_jit: bool,
        compat_mode: bool,
    ) -> Result<i64, DriverError> {
        Self::run_with_host_and_limit_inner(
            source,
            trace,
            None,
            enable_jit,
            false,
            false,
            false,
            compat_mode,
            None,
        )
        .map(|v| v.to_i64())
    }

    /// Run a classic script (top-level statements, no `main`) with a custom host,
    /// as a browser runs a `<script>` element. Scripts do not share globals yet.
    pub fn run_script_with_host<H: HostHooks + 'static>(
        host: &H,
        source: &str,
        enable_jit: bool,
    ) -> Result<(), DriverError> {
        let wrapped = wrap_classic_script(source);
        Self::run_with_host(host, &wrapped, false, enable_jit, false).map(|_| ())
    }

    pub fn run_to_string(source: &str) -> Result<String, DriverError> {
        let host = CliHost;
        with_host(&host, || {
            Self::run_with_host_and_limit_inner(
                source, false, None, false, false, false, false, false, None,
            )
            .map(|v| format!("{}", v))
        })
    }

    fn run_with_host_and_limit_inner(
        source: &str,
        trace: bool,
        cancel: Option<&AtomicBool>,
        enable_jit: bool,
        emit_jit_stats: bool,
        enable_infinite_loop_detection: bool,
        test262_mode: bool,
        compat_mode: bool,
        step_limit: Option<u64>,
    ) -> Result<Value, DriverError> {
        // Functions inside top-level ones.
        let script = Self::ast_later(source, 1)?;
        let (funcs, global_funcs) = lower_script_with_globals(&script)?;
        let entry = funcs
            .iter()
            .position(|f| f.name.as_deref() == Some("main"))
            .ok_or_else(|| DriverError::Diagnostic {
                diagnostics: vec![Diagnostic::error(
                    ErrorCode::RunNoMain,
                    "no main function found",
                    None,
                )],
                source: Some(source.to_string()),
            })?;
        let mut chunks: Vec<_> = crate::ir::compile_functions(&funcs)
            .into_iter()
            .map(|compiled| compiled.chunk)
            .collect();
        crate::ir::bytecode::attach_source(chunks.iter_mut(), &std::rc::Rc::from(source));
        let init_entry = funcs
            .iter()
            .position(|f| f.name.as_deref() == Some("__init__"));

        if enable_jit && cancel.is_none() && init_entry.is_none() && step_limit.is_none() {
            let mut jit = crate::backend::JitSession::new();
            let chunk = &chunks[entry];
            if let Ok(Some(result)) = jit.try_compile(entry, chunk) {
                if emit_jit_stats {
                    eprintln!(
                        "jit-stats: mode=eager attempts={} compiled=1 rejected=0 hits=1 threshold=1",
                        jit.compilation_attempt_count()
                    );
                }
                return Ok(Value::Int(result as i32));
            }
            if emit_jit_stats {
                eprintln!(
                    "jit-stats: mode=eager attempts={} compiled=0 rejected=1 hits=0 threshold=1",
                    jit.compilation_attempt_count()
                );
            }
        }

        let program = Program {
            chunks: std::rc::Rc::new(crate::vm::ChunkTable::from(chunks)),
            entry,
            init_entry,
            global_funcs,
            nested: None,
        };
        let (result, heap, jit_stats) =
            crate::vm::interpret_program_with_limit_and_cancel_and_stats(
                &program,
                trace,
                step_limit,
                cancel,
                test262_mode,
                compat_mode,
                enable_jit,
                enable_infinite_loop_detection,
            );
        if emit_jit_stats {
            if let Some(stats) = jit_stats {
                eprintln!(
                    "jit-stats: mode=tiering threshold={} attempts={} compiled={} rejected={} precheck_rejected={} hits={} compiled_chunks={} rejected_chunks={}",
                    stats.hot_call_threshold,
                    stats.compile_attempts,
                    stats.compile_successes,
                    stats.compile_rejections,
                    stats.precheck_rejections,
                    stats.jit_invocations,
                    stats.compiled_chunk_count,
                    stats.rejected_chunk_count,
                );
            } else {
                eprintln!("jit-stats: mode=tiering disabled");
            }
        }
        let completion = result?;
        let value = match completion {
            Completion::Return(v) => v,
            Completion::Normal(v) => v,
            Completion::Throw(v) => return Err(uncaught(&heap, &v, source, 0)),
        };
        Ok(value)
    }
}

/// The error for an exception nothing caught.
pub(crate) fn uncaught(
    heap: &crate::runtime::heap::Heap,
    value: &Value,
    source: &str,
    line_offset: u32,
) -> DriverError {
    let mut msg = heap.format_thrown_value(value);
    // Where it was thrown: an error object carries its own position (set by
    // its first throw, in the script that threw it); other values use the
    // site of the most recent throw.
    let own = match value {
        Value::Object(id) => match (heap.get_prop(*id, "lineNumber"), heap.get_prop(*id, "columnNumber")) {
            (Value::Int(line), Value::Int(column)) => {
                let place = (line.max(0) as u32, column.max(0) as u32);
                let text = heap.last_throw_site.as_ref().filter(|site| (site.0, site.1) == place).and_then(|site| site.2.clone());
                Some((place.0, place.1, text))
            }
            _ => None,
        },
        _ => None,
    };
    let site = own.or_else(|| heap.last_throw_site.clone());
    if let Some((line, column, text)) = site {
        let near = text
            .as_deref()
            .and_then(|text| text.lines().nth((line as usize).saturating_sub(1)))
            .map(|text| crate::diagnostics::span::text_from_column(text, column, 80))
            .unwrap_or_default();
        let line = line.saturating_sub(line_offset);
        msg = if near.is_empty() {
            format!("{msg} (at {line}:{column})")
        } else {
            format!("{msg} (at {line}:{column}, near `{near}`)")
        };
    }
    let diag = if msg.contains("is not a function") {
        crate::diagnostics::callee_not_function_diagnostic(msg)
    } else {
        Diagnostic::error(
            ErrorCode::RunUncaughtException,
            format!("uncaught exception: {}", msg),
            None,
        )
        .with_cause("an exception was thrown and not caught by try/catch")
        .with_help("wrap the throwing code in try/catch or ensure errors are handled")
    };
    DriverError::Diagnostic {
        diagnostics: vec![diag],
        source: Some(source.to_string()),
    }
}

/// Wraps top-level script code in the `main` entry the runner expects,
/// with `this` bound to the global object.
/// Lines `wrap_classic_script` puts before the script's own first line.
pub(crate) const CLASSIC_SCRIPT_LINES_BEFORE: u32 = 2;

pub(crate) fn wrap_classic_script(source: &str) -> String {
    let hashbang;
    let source = match source.strip_prefix("#!") {
        Some(rest) => {
            hashbang = format!("//{rest}");
            hashbang.as_str()
        }
        None => source,
    };
    format!(
        "function main() {{
function __liora_script__() {{
{}
}}
__liora_script__.call(globalThis);
return 0;
}}
",
        source
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct CaptureHost(Rc<RefCell<Vec<String>>>);

    impl crate::host::HostHooks for CaptureHost {
        fn print(&self, args: &[&str]) {
            for s in args {
                self.0.borrow_mut().push((*s).to_string());
            }
        }
    }

    #[test]
    fn run_script_with_host_runs_top_level_code() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = CaptureHost(captured.clone());
        let r = Driver::run_script_with_host(
            &host,
            "var xs = [1, 2, 3].map(function (v) { return v * 2; });
function main() { return 1; }
console.log(xs.join(','), main());",
            false,
        );
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        assert_eq!(captured.borrow().as_slice(), &["2,4,6", "1"]);
    }

    #[test]
    fn array_methods_accept_string_receivers() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = CaptureHost(captured.clone());
        let r = Driver::run_script_with_host(
            &host,
            "console.log(Array.prototype.slice.call(\"abc\").join(\"|\")); console.log(\"xyz\".indexOf(\"yz\"));",
            false,
        );
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        assert_eq!(captured.borrow().as_slice(), &["a|b|c", "1"]);
    }

    #[test]
    fn string_split_limit_reaches_builtin() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = CaptureHost(captured.clone());
        let r = Driver::run_script_with_host(
            &host,
            "console.log(\"abc\".split(\",\", 0).length); console.log(\"a,b,c\".split(\",\", 2).length);",
            false,
        );
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        assert_eq!(captured.borrow().as_slice(), &["0", "2"]);
    }

    #[test]
    fn builtin_functions_convert_through_to_string() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = CaptureHost(captured.clone());
        let r = Driver::run_script_with_host(
            &host,
            "console.log(\"\" + Math.max); console.log(`${Math.max}`.slice(0, 13));",
            false,
        );
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        assert_eq!(captured.borrow().as_slice(), &["function max() { [native code] }", "function max("]);
    }

    #[test]
    fn object_binding_accepts_string_and_number_keys() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = CaptureHost(captured.clone());
        let r = Driver::run_script_with_host(
            &host,
            "function f(o){ let {'a-b': x, c: y, 2: z = 5} = o; return x + y + z; } console.log(f({'a-b': 1, c: 2, 2: 3}));",
            false,
        );
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        assert_eq!(captured.borrow().as_slice(), &["6"]);
    }

    #[test]
    fn object_binding_computed_keys() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = CaptureHost(captured.clone());
        let r = Driver::run_script_with_host(
            &host,
            "function f(o, k){ const {[k]: v, z} = o; return v + z; } function g({['p' + 1]: q = 9}){ return q; } console.log(f({a: 1, z: 2}, 'a'), g({}));",
            false,
        );
        assert!(r.is_ok(), "{:?}", r.err().map(|e| e.to_string()));
        assert_eq!(captured.borrow().as_slice(), &["3", "9"]);
    }

    #[test]
    fn run_with_host_custom_print() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let host = CaptureHost(captured.clone());
        let r = Driver::run_with_host(
            &host,
            "function main() { print(\"hi\"); return 0; }",
            false,
            false,
            false,
        );
        assert!(r.is_ok());
        let v = captured.borrow();
        assert_eq!(v.as_slice(), &["hi"]);
    }

    #[test]
    fn optional_chains_skip_the_rest_of_the_chain() {
        assert_eq!(
            Driver::run(
                "function main() {
  var a = null, b = { c: { d: 1 }, f: function() { return this; } }, s = 0;
  if (a?.b.c() === undefined) s += 1;
  if (a?.[0].q === undefined) s += 2;
  if (b?.x?.y.z === undefined) s += 4;
  if (b?.f().c.d === 1) s += 8;
  if (b.x?.y.z.w() === undefined) s += 16;
  return s;
}"
            )
            .ok(),
            Some(31)
        );
    }

    #[test]
    fn regexp_flags_and_source_are_prototype_accessors() {
        assert_eq!(
            Driver::run(
                "function main() {
  var r = /a(b)/gi, s = 0;
  if (r.global && r.ignoreCase && !r.sticky && r.flags === 'gi' && r.source === 'a(b)') s += 1;
  if (!r.hasOwnProperty('global') && !('flags' in Object.getOwnPropertyNames(r))) s += 2;
  if (Object.keys(r).length === 0) s += 4;
  if (RegExp.prototype.global === undefined && RegExp.prototype.source === '(?:)') s += 8;
  if (/x/dsuy.hasIndices && /x/y.sticky) s += 16;
  return s;
}"
            )
            .ok(),
            Some(31)
        );
    }

    #[test]
    fn string_positions_count_utf16_code_units() {
        assert_eq!(
            Driver::run(
                "function main() {
  var s = 'a\u{1F600}bé', s2 = 0;
  if (s.length === 5) s2 += 1;
  if (s.charCodeAt(2) === 56832 && s.charCodeAt(3) === 98) s2 += 2;
  if (s.indexOf('b') === 3 && s.indexOf('é') === 4 && s.lastIndexOf('a') === 0) s2 += 4;
  if (s.slice(1, 3).length === 2 && s.substring(3).length === 2 && s[4] === 'é') s2 += 8;
  return s2;
}"
            )
            .ok(),
            Some(15)
        );
    }

    #[test]
    fn function_to_string_is_the_exact_source_slice() {
        let r = Driver::run(
            "function main() {
  var obj = { get p() { return 2; }, async am() {}, *gm() {} };
  var s = 0;
  if (Object.getOwnPropertyDescriptor(obj, 'p').get.toString() === 'get p() { return 2; }') s += 1;
  if (obj.am.toString() === 'async am() {}') s += 2;
  if (obj.gm.toString() === '*gm() {}') s += 4;
  class K  { static s() { } }
  if (K.s.toString() === 's() { }') s += 8;
  if ((function(){}).name === '' && (function(){}).bind(null).toString() === 'function () { [native code] }') s += 16;
  return s;
}",
        );
        assert_eq!(r.ok(), Some(31));
    }

    #[test]
    fn finally_runs_when_an_exception_leaves_a_loop() {
        assert_eq!(
            Driver::run(
                "function main() {
  var out = '';
  function inner() { throw 1; }
  try { try { inner(); } finally { out += 'a'; } } catch (e) { out += 'b'; }
  try { try { for (var i = 0; i < 3; i++) { if (i === 1) inner(); } } finally { out += 'c'; } } catch (e) { out += 'd'; }
  try { try { while (true) { inner(); } } finally { out += 'e'; } } catch (e) { out += 'f'; }
  try { try { for (var j of [1, 2]) { inner(); } } finally { out += 'g'; } } catch (e) { out += 'h'; }
  return out.length * 1000 + out.charCodeAt(0) * 10 + (out.indexOf('a') === 0 ? 1 : 0);
}"
            )
            .ok(),
            Some(8971)
        );
    }

    #[test]
    fn named_class_expression_binds_its_name_over_an_outer_binding() {
        assert_eq!(
            Driver::run(
                "function main() {
  return (function (e) {
    let d = class e { m() { return new e().v; } constructor() { this.v = 9; } };
    return new d().m() + (typeof e === 'object' ? 1 : 0);
  })({ outer: true });
}"
            )
            .ok(),
            Some(10)
        );
    }

    #[test]
    fn each_derived_class_calls_its_own_parent_constructor() {
        assert_eq!(
            Driver::run(
                "function main() {
  class L { constructor() { this.depth = 1; } }
  class b extends L { constructor() { super(); this.depth += 1; } }
  class C extends b { constructor() { super(); this.depth += 10; } }
  return new C().depth;
}"
            )
            .ok(),
            Some(12)
        );
    }

    #[test]
    fn static_members_are_inherited_through_the_class_chain() {
        assert_eq!(
            Driver::run(
                "function main() {
  class L { static getAll() { return [1, 2]; } }
  class b extends L { static count(e) { return L.getAll().length; } }
  class C extends b { static displayName = 'c'; }
  return C.count(0) + (C.getAll().length) + (C.displayName === 'c' ? 10 : 0);
}"
            )
            .ok(),
            Some(14)
        );
    }

    #[test]
    fn finally_runs_on_return_break_and_continue() {
        assert_eq!(
            Driver::run(
                "function main() {
  var log = 0;
  function f() { try { return 1; } finally { log += 10; } }
  function g() { for (var i = 0; i < 3; i++) { try { if (i == 1) break; } finally { log += 100; } } }
  function h() { var s = 0; for (var i = 0; i < 3; i++) { try { if (i == 1) continue; s += 1; } finally { s += 10; } } return s; }
  function nested() { try { try { return 5; } finally { log += 1000; } } finally { log += 10000; } }
  var r = f();
  g();
  var n = nested();
  return r + log + h() * 0 + n;
}"
            )
            .ok(),
            // f: 1 + 10; g: 200; nested: 5 + 11000 => 1 + 10 + 200 + 11000 + 5 = 11216
            Some(11216)
        );
    }

    #[test]
    fn captured_bindings_win_over_same_named_globals() {
        assert_eq!(
            Driver::run(
                "function main() {
  globalThis.document = {};
  globalThis.window = {};
  var r = 0;
  (function () { var document; (function () { function b() { return typeof document; } if (b() === 'undefined') r += 1; })(); })();
  (function () { var document; (function () { (function () { if (document === undefined) r += 10; })(); })(); })();
  (function () { let window; (function () { if (typeof window === 'undefined') r += 100; })(); })();
  (function (document) { (function () { if (typeof document === 'undefined') r += 1000; })(); })(undefined);
  (function () { var document = 5; (function () { if (typeof document === 'number') r += 10000; })(); })();
  return r;
}"
            )
            .ok(),
            Some(11111)
        );
    }

    #[test]
    fn array_holes_are_not_elements() {
        assert_eq!(
            Driver::run(
                "function main() {
  var a = [, 1];
  var n = 0;
  if (!(0 in a)) n += 1;
  if (Object.keys(a).length === 1) n += 2;
  var seen = 0;
  [1, , 3].forEach(function () { seen += 1; });
  if (seen === 2) n += 4;
  var b = new Array(3);
  if (b.length === 3 && !(1 in b) && JSON.stringify(b) === '[null,null,null]') n += 8;
  return n;
}"
            )
            .ok(),
            Some(15)
        );
    }

    #[test]
    fn finally_keeps_each_try_own_pending_exception() {
        assert_eq!(
            Driver::run(
                "function main() {
  var n = 0;
  function a() { try { try { throw 5; } finally { n += 1; } } catch (e) { return e; } }
  function b() { for (;;) { try { throw 1; } finally { break; } } try { n += 10; } finally { n += 100; } return 0; }
  function c() { try { try { return 1; } finally { throw 2; } } catch (e) { return e + 20; } }
  var x = a() + b() + c();
  return x + n;
}"
            )
            .ok(),
            // a: 5 (n += 1); b: 0 (n += 110); c: 22. x = 27; n = 111.
            Some(138)
        );
    }

    #[test]
    fn arguments_are_iterable_and_strict_callee_throws() {
        assert_eq!(
            Driver::run(
                "function main() {
  var n = 0;
  function f() { if (typeof arguments[Symbol.iterator] === 'function') n += 1; return [...arguments].length; }
  n += f(1, 2, 3) * 10;
  function s() { 'use strict'; try { arguments.callee; return 0; } catch (e) { return 100; } }
  n += s();
  function g() { var t = 0; for (var v of arguments) t += v; return t; }
  n += g(4, 5) * 1000;
  return n;
}"
            )
            .ok(),
            // n += f() * 10 keeps the old n (0): 30; then 100; then 9000 (the +1 is overwritten).
            Some(9130)
        );
    }

    #[test]
    fn indirect_eval_this_is_the_global_object_even_when_strict() {
        assert_eq!(
            Driver::run(
                "function main() {
  var a = (0, eval)(\"'use strict'; this === globalThis\");
  var b = (0, eval)('this === globalThis');
  return (a ? 1 : 0) + (b ? 10 : 0);
}"
            )
            .ok(),
            Some(11)
        );
    }

    #[test]
    fn for_in_continue_from_a_finally_advances_the_loop() {
        assert_eq!(
            Driver::run(
                "function main() {
  var mycars = ['a', 'b', 'c'], x, n = 0, fin = 0;
  for (x in mycars) { try { n += 1; throw 'e'; } finally { fin = 1; continue; } }
  return n * 10 + fin;
}"
            )
            .ok(),
            Some(31)
        );
    }

    #[test]
    fn accessors_are_read_by_values_assign_spread_and_key_order() {
        assert_eq!(
            Driver::run(
                "function main() {
  var q = {};
  Object.defineProperty(q, 'x', { enumerable: true, get: function () { return 2; } });
  var r = {};
  Object.defineProperty(r, 'a', { enumerable: true, get: function () { return 5; } });
  r.b = 1;
  var n = Object.values(q)[0] + Object.values(r)[0] + Object.assign({}, r).a + ({ ...r }).a;
  if (Object.keys(r)[0] === 'a') n += 100;
  return n;
}"
            )
            .ok(),
            Some(117)
        );
    }

    #[test]
    fn console_has_info_warn_error_and_debug() {
        assert_eq!(
            Driver::run(
                "function main() {
  console.info('info line');
  console.debug('debug line');
  console.warn('warn line');
  console.error('error line');
  return typeof console.warn === 'function' && typeof console.error === 'function' ? 7 : 0;
}"
            )
            .ok(),
            Some(7)
        );
    }

    #[test]
    fn get_prototype_of_a_function_is_its_parent_class_or_function_prototype() {
        assert_eq!(
            Driver::run(
                "function main() {
  var CXj = function () {};
  var P = class extends CXj {};
  var r = 0;
  if (Object.getPrototypeOf(P) === CXj) r += 1;
  if (Object.getPrototypeOf(CXj) === Function.prototype) r += 10;
  if (Object.getPrototypeOf(Math.max) === Function.prototype) r += 100;
  if (Object.getPrototypeOf(Object.getPrototypeOf(CXj)) === Object.prototype) r += 1000;
  return r;
}"
            )
            .ok(),
            Some(1111)
        );
    }

    #[test]
    fn functions_compiled_on_first_call_keep_their_source_and_constants() {
        assert_eq!(
            Driver::run(
                "function outer() { return function g() { return 4; }; }
function main() {
  var g = outer();
  var inner = function () { return 7; };
  return g() * 10 + inner() + g.toString().length * 1000;
}"
            )
            .ok(),
            Some(40 + 7 + 26_000)
        );
    }

    #[test]
    fn function_expressions_in_parameter_defaults_are_lowered() {
        assert_eq!(
            Driver::run(
                "function f(a, g = () => 5, { h = function () { return 2; } } = {}) { return g() + h() + a; }
function main() {
  var o = { m(x = () => 3) { return x(); } };
  var arrow = (p = function () { return 4; }) => p();
  return f(1) * 10 + o.m() + arrow() * 100;
}"
            )
            .ok(),
            Some(80 + 3 + 400)
        );
    }

    #[test]
    fn instance_fields_run_before_the_constructor_body_and_after_super() {
        assert_eq!(
            Driver::run(
                "function main() {
  class A { a = 1; constructor() { this.seen = this.a; } }
  class B extends A {
    b = this.a + 10;
    #p = 5;
    ['c' + 1] = 7;
    arrow = () => this.b;
    constructor() { super(); this.sawB = this.b; }
    p() { return this.#p; }
  }
  class D extends A {}
  var x = new B();
  var d = new D();
  return x.seen * 1 + x.b * 10 + x.p() * 100 + x.c1 * 1000 + x.arrow() * 10000 + d.a * 100000 + x.sawB * 1000000;
}"
            )
            .ok(),
            Some(1 + 110 + 500 + 7000 + 110000 + 100000 + 11_000_000)
        );
    }

    #[test]
    fn proxies_of_proxies_and_reflect_reach_the_traps_and_the_target() {
        assert_eq!(
            Driver::run_to_string(
                r#"function main() {
  var seen = [], out = [];
  var raw = { data: 1, n: 2, get self() { return this === outer; } };
  var inner = new Proxy(raw, {
    get: (t, k) => { seen.push('get ' + String(k)); return Reflect.get(t, k); },
    has: (t, k) => { seen.push('has ' + k); return Reflect.has(t, k); },
    set: (t, k, v, r) => { seen.push('set ' + k); return Reflect.set(t, k, v, r); },
    deleteProperty: (t, k) => { seen.push('delete ' + k); return Reflect.deleteProperty(t, k); }
  });
  var outer = new Proxy(inner, { get: (t, k, r) => k === 'key' ? 'key' : Reflect.get(t, k, r) });
  var { data, n } = outer;
  out.push(outer.key, data, n, Reflect.get(inner, 'data'), 'n' in outer, Reflect.has(outer, 'nope'));
  outer.added = 5;
  out.push(raw.added, Reflect.set(outer, 'more', 6, outer), raw.more, delete outer.n, Reflect.deleteProperty(outer, 'more'), 'n' in raw, raw.more);
  var bare = new Proxy(new Proxy(raw, {}), {});
  out.push(bare.data, 'data' in bare, Reflect.get(bare, 'data'), Reflect.set(bare, 'z', 9), raw.z, bare.z, delete bare.z, raw.z);
  var defined = [];
  var watched = new Proxy({}, { defineProperty: (t, k, d) => { defined.push(k + Object.keys(d).length); return Reflect.defineProperty(t, k, d); } });
  out.push(Reflect.set(watched, 'a', 1), Reflect.set(watched, 'a', 2), watched.a, defined.join());
  var list = new Proxy([1, 2], { get: (t, k, r) => Reflect.get(t, k, r), set: (t, k, v, r) => Reflect.set(t, k, v, r) });
  list.push(3); list[0] = 7;
  out.push(list.length, list[0], list.map(x => x * 2).join('+'));
  var revoked = Proxy.revocable({}, {}); revoked.revoke();
  try { Reflect.get(revoked.proxy, 'x'); } catch (e) { out.push(e.name); }
  return out.join() + ' | ' + seen.join();
}"#
            )
            .expect("run"),
            "key,1,2,1,true,false,5,true,6,true,true,false,,1,true,1,true,9,9,true,,true,true,2,a4,a1,3,7,14+4+6,TypeError | \
get data,get n,get data,has n,has nope,set added,set more,delete n,delete more"
        );
    }

    #[test]
    fn a_parent_that_returns_an_object_gives_it_to_every_class_below() {
        assert_eq!(
            Driver::run(
                "function main() {
  var made = {};
  function Host() { return made; }
  class P extends Host { base = 1; }
  class Q extends P { #own = 2; own() { return this.#own; } constructor(...a) { super(...a); } }
  class T extends Q { a = 3; constructor(x) { super(x), this.seen = this.a; } }
  class U extends Q { a = 4; constructor(x) { if (x) { let r = super(1); this.same = r === this; } else super(); } }
  var t = new T(5);
  var first = (t === made) + made.base * 10 + t.own() * 100 + made.seen * 1000;
  var u = new U(1);
  class N { f = () => 1; #g = function () {}; name() { return this.f.name + this.#g.name; } }
  return first + u.a * 10000 + u.same * 100000 + (new N().name() === 'f#g') * 1000000;
}"
            )
            .ok(),
            Some(1 + 10 + 200 + 3000 + 40000 + 100000 + 1000000)
        );
    }

    #[test]
    fn static_fields_and_blocks_run_once_on_the_class() {
        assert_eq!(
            Driver::run(
                "function main() { class K { static n = 4; static m = K.n * 2; static { K.k = K.m + 1; } } return K.n + K.m * 10 + K.k * 100; }"
            )
            .ok(),
            Some(4 + 80 + 900)
        );
    }

    #[test]
    fn top_level_function_expressions_capture_their_outer_parameters() {
        assert_eq!(
            Driver::run(
                "var t = function (e) { return function () { function d(x) { return x; } return e + d(1); }; };
var d = { createElement: function () { return 'created'; } };
var u = function () { return d.createElement('iframe'); };
function main() { return t(7)() * 10 + (u() === 'created' ? 1 : 0); }"
            )
            .ok(),
            Some(81)
        );
    }

    #[test]
    fn assignments_to_undeclared_names_are_runtime_globals_not_lowering_errors() {
        assert_eq!(
            Driver::run(
                "VW = 4;
function main() {
  var r = 0;
  (function () { zz9 = 3; })();
  if (zz9 === 3) r += 1;
  if (VW === 4) r += 10;
  if (typeof later === 'function') r += 100;
  return r;
}
function later() {}"
            )
            .ok(),
            Some(111)
        );
    }

    #[test]
    fn maps_sets_dates_and_promises_keep_own_properties() {
        assert_eq!(
            Driver::run(
                "class Counted extends Map {
  #hidden = 5;
  constructor(n) { super(); this.n = n; }
  get twice() { return this.n * 2; }
  set level(v) { this.n = v; }
  hidden() { return this.#hidden; }
}
function Old() { var self = Reflect.construct(Map, [], this.constructor) || this; self.size2 = 3; return self; }
Old.prototype = Object.create(Map.prototype, { constructor: { value: Old } });
function main() {
  var bad = [];
  var ok = function (name, value) { if (!value) bad.push(name); };
  [new Map(), new Set(), new Date(0), Promise.resolve(1), new WeakMap()].forEach(function (v, i) {
    v.x = 7; v['y' + i] = 8;
    ok('get' + i, v.x === 7 && v['y' + i] === 8);
    ok('in' + i, 'x' in v && !('z' in v) && v.hasOwnProperty('x'));
    ok('keys' + i, Object.keys(v).join() === 'x,y' + i);
    ok('delete' + i, delete v.x && v.x === undefined && !('x' in v));
    Object.defineProperty(v, 'half', { get: function () { return 0.5; }, configurable: true });
    ok('accessor' + i, v.half === 0.5 && Object.keys(v).length === 1);
    ok('reflect' + i, Reflect.set(v, 'q', 1) && Reflect.get(v, 'q') === 1 && Reflect.has(v, 'q'));
    ok('assign' + i, Object.assign(v, { w: 2 }).w === 2);
  });
  var m = new Map([[1, 2]]); m.x = 1;
  ok('entries', m.size === 1 && m.get(1) === 2 && m.get('x') === undefined && new Map().x === undefined);
  var c = new Counted(4);
  ok('field', c.n === 4 && c.hidden() === 5 && c instanceof Counted);
  ok('getter', c.twice === 8 && c['twice'] === 8);
  c.level = 6; ok('setter', c.n === 6);
  c.set('k', 'v'); ok('subclass map', c.size === 1 && c.get('k') === 'v');
  ok('old style', new Old().size2 === 3 && new Old() instanceof Old);
  if (bad.length) throw new Error(bad.join(' '));
  return 1;
}"
            )
            .map_err(|error| error.to_string()),
            Ok(1)
        );
    }

    #[test]
    fn array_expando_properties_are_copied_and_listed() {
        assert_eq!(
            Driver::run(
                "function main() {
  var r = 0;
  var a = Object.assign([], { a: { b: 1 } });
  if (a.a && a.a.b === 1) r += 1;
  var d = []; Object.defineProperty(d, 'x', { value: 2, enumerable: true }); if (d.x === 2) r += 10;
  var e = Object.assign([], { q: 3 }); if (e.q === 3) r += 100;
  var f = []; Reflect.set(f, 'z', 4); if (f.z === 4) r += 1000;
  var k = Object.keys(Object.assign([], { m: 1 })); if (k.length === 1 && k[0] === 'm') r += 10000;
  var j = JSON.stringify(Object.assign([1], { n: 2 })); if (j === '[1]') r += 100000;
  var c = 0; for (var key in Object.assign([], { y: 1 })) c++; if (c === 1) r += 1000000;
  return r;
}"
            )
            .ok(),
            Some(1111111)
        );
    }

    #[test]
    fn invalid_array_lengths_are_range_errors() {
        assert_eq!(
            Driver::run(
                "function main() {
  var r = 0;
  try { var x = []; x.length = -1; } catch (e) { if (e instanceof RangeError) r += 1; }
  try { var y = []; y.length = undefined; } catch (e) { if (e instanceof RangeError) r += 10; }
  try { new Array(-1); } catch (e) { if (e instanceof RangeError) r += 100; }
  try { new Array(2.5); } catch (e) { if (e instanceof RangeError) r += 1000; }
  if (new Array(3).length === 3) r += 10000;
  return r;
}"
            )
            .ok(),
            Some(11111)
        );
    }

    #[test]
    fn new_target_is_the_constructor_on_every_construction_shape() {
        let cases = [
            ("function F() { this.t = new.target === F; } function main() { return (new F()).t ? 1 : 0; }", 1),
            ("function H() { this.t = new.target ? 1 : 0; } function main() { return (new H()).t; }", 1),
            ("function H() { return new.target ? 1 : 0; } function main() { return H(); }", 0),
            ("function main() { class K { constructor() { this.v = new.target === K; } } return new K().v ? 1 : 0; }", 1),
            ("function main() { class B { constructor() { this.nt = new.target; } } class D extends B { constructor() { super(); } } return new D().nt === D ? 1 : 0; }", 1),
            ("function main() { function A() { var f = () => new.target === A; this.r = f(); } return new A().r ? 1 : 0; }", 1),
            ("function main() { function R() { this.ok = new.target === R; } return Reflect.construct(R, [], R).ok ? 1 : 0; }", 1),
            ("function main() { function R() { this.nt = new.target; } function S() {} return Reflect.construct(R, [], S).nt === S ? 1 : 0; }", 1),
        ];
        for (source, expected) in cases {
            assert_eq!(Driver::run(source).ok(), Some(expected), "{source}");
        }
    }

    #[test]
    fn in_works_on_internal_objects_and_its_type_error_is_catchable() {
        assert_eq!(
            Driver::run(
                "function main() {
  var r = 0;
  if ('then' in Promise.resolve()) r += 1;
  try { 'x' in 5; } catch (e) { if (e instanceof TypeError) r += 10; }
  if ('get' in new Map()) r += 100;
  if ('add' in new Set()) r += 1000;
  if ('getTime' in new Date()) r += 10000;
  if (!('zz' in Promise.resolve())) r += 100000;
  return r;
}"
            )
            .ok(),
            Some(111111)
        );
    }

    #[test]
    fn a_rejected_await_is_caught_by_the_caller() {
        assert_eq!(
            Driver::run(
                "async function bad() { await Promise.reject(new TypeError('x')); }
function main() { var r = 0; var p = bad(); p.catch(function () { r = 1; }); return r; }"
            )
            .ok(),
            Some(0)
        );
    }

    #[test]
    fn reflect_construct_takes_the_prototype_from_new_target() {
        let cases = [
            ("function main() { function B() {} B.prototype = { m() { return 1; } }; return Reflect.construct(class A {}, [], B).m(); }", 1),
            ("function main() { function B() {} B.prototype = { m() { return 1; } }; return Reflect.construct(function F() { this.x = 1; }, [], B).m(); }", 1),
            ("function main() { class A2 { constructor() { this.k = 1; } } class C extends A2 {} return Reflect.construct(A2, [], C) instanceof C ? 1 : 0; }", 1),
            ("function main() { class A2 { constructor() { this.k = 1; } } function V() { return Reflect.construct(A2, arguments, new.target || V); } V.prototype = Object.create(A2.prototype); V.prototype.m = function () { return 2; }; return new V().m(); }", 2),
            ("function main() { function B() {} return Reflect.construct(Array, [], B) instanceof B ? 1 : 0; }", 1),
            ("function main() { function B() {} B.prototype = Object.create(Map.prototype); return Reflect.construct(Map, [], B) instanceof B ? 1 : 0; }", 1),
        ];
        for (source, expected) in cases {
            assert_eq!(Driver::run(source).ok(), Some(expected), "{source}");
        }
    }

    #[test]
    fn cached_property_reads_see_every_later_write() {
        let cases = [
            // A write to the prototype after a miss on the child.
            ("function main() { var o = {}; var a = o.x; Object.prototype.x = 7; var b = o.x; delete Object.prototype.x; return (a === undefined && b === 7) ? 1 : 0; }", 1),
            // An own write shadows the inherited value read earlier.
            ("function main() { var P = {v: 1}; var c = Object.create(P); var a = c.v; c.v = 2; return a * 10 + c.v; }", 12),
            // Deleting the shadowing own property exposes the prototype again.
            ("function main() { var P = {v: 1}; var c = Object.create(P); c.v = 2; var a = c.v; delete c.v; return a * 10 + c.v; }", 21),
            // Changing the prototype link.
            ("function main() { var P = {v: 1}, Q = {v: 5}; var c = Object.create(P); var a = c.v; Object.setPrototypeOf(c, Q); return a * 10 + c.v; }", 15),
            // An accessor defined on the prototype after a read.
            ("function main() { var P = {}; var c = Object.create(P); var a = c.v; Object.defineProperty(P, 'v', {get: function () { return 9; }}); return (a === undefined ? 1 : 0) * 100 + c.v; }", 109),
            // An accessor replacing an own data property after a read.
            ("function main() { var o = {v: 1}; var a = o.v; Object.defineProperty(o, 'v', {get: function () { return 5; }}); return a * 10 + o.v; }", 15),
            // Deleting an inherited property from the prototype.
            ("function main() { var P = {v: 4}; var c = Object.create(P); var a = c.v; delete P.v; return a * 10 + (c.v === undefined ? 1 : 0); }", 41),
            // Named properties on arrays.
            ("function main() { var arr = [1]; var a = arr.foo; arr.foo = 3; return (a === undefined ? 1 : 0) * 10 + arr.foo; }", 13),
            // Replacing a built-in method that an array read through the prototype.
            ("function main() { var arr = []; var f = arr.push; Array.prototype.push = function () { return 42; }; return arr.push(1); }", 42),
            // A write to one object does not leak into another object with the same key.
            ("function main() { var a = {x: 1}; var b = {x: 2}; var r = a.x; b.x = 5; return a.x * 10 + b.x; }", 15),
            // Prototype methods of constructed objects change under the cache.
            ("function main() { function F() {} F.prototype.m = 1; var o = new F(); var a = o.m; F.prototype.m = 2; return a * 10 + o.m; }", 12),
            // A hot loop keeps returning the current value.
            ("function main() { var s = 0; var o = {x: 2}; for (var i = 0; i < 10; i++) { s += o.x; } return s; }", 20),
            // Writes made by built-ins (they go through the same heap mutators).
            ("function main() { var o = {x: 1}; var a = o.x; Object.defineProperty(o, 'x', {value: 5}); return a * 10 + o.x; }", 15),
            ("function main() { var o = {x: 1}; var a = o.x; Object.assign(o, {x: 3}); return a * 10 + o.x; }", 13),
            ("function main() { var P = {v: 1}; var c = Object.create(P); var a = c.v; Reflect.set(P, 'v', 4); return a * 10 + c.v; }", 14),
            ("function main() { var P = {v: 1}; var c = Object.create(P); var a = c.v; Object.defineProperty(P, 'v', {value: 6}); return a * 10 + c.v; }", 16),
            ("function main() { var o = {x: 1}; var a = o.x; Object.setPrototypeOf(o, {x: 9}); delete o.x; return a * 10 + o.x; }", 19),
        ];
        for (source, expected) in cases {
            assert_eq!(Driver::run(source).ok(), Some(expected), "{source}");
        }
    }

    #[test]
    fn derived_classes_run_their_fields_on_every_construction_shape() {
        assert_eq!(
            Driver::run(
                "class N { listeners = new Set; add = e => { this.listeners.add(e); }; }
class L {
  _changeCallbacks = new N;
  _syncWiths = [];
  static initialized = 1;
  static displayName;
  constructor(e, t) { this._dispatcher = e; this._t = t; }
  addChangeListener = this._changeCallbacks.add;
  syncWith(e) { e.forEach(x => x._syncWiths.push(this)); }
}
class A extends L { }
class B extends L { x = 5; constructor(...args) { super(...args); this.y = this.x + 1; } }
class C extends L { constructor(a, b) { super(a, b); } }
class D extends B { z = 7; }
function main() {
  var r = 0;
  var a = new A(1, 2); if (Array.isArray(a._syncWiths)) r += 1;
  var b = new B(1, 2); if (b.y === 6) r += 10;
  var c = new C(1, 2); if (Array.isArray(c._syncWiths)) r += 100;
  var d = new D(1, 2); if (d.z === 7 && Array.isArray(d._syncWiths) && d.y === 6) r += 1000;
  var anon = new (class extends L {})(1, 2); if (Array.isArray(anon._syncWiths)) r += 10000;
  var rc = Reflect.construct(L, [1, 2], A); if (Array.isArray(rc._syncWiths)) r += 100000;
  var Q, R = (Q = class extends L {}, Q); var q = new R(1); if (Array.isArray(q._syncWiths)) r += 1000000;
  new L(1, 2).syncWith([a]); if (a._syncWiths.length === 1) r += 10000000;
  return r;
}"
            )
            .ok(),
            Some(11111111)
        );
    }

    #[test]
    fn the_in_operator_and_own_property_checks_see_function_properties() {
        assert_eq!(
            Driver::run(
                "function main() {
  function f() {} f.x = 1;
  var r = 0;
  if ('x' in f) r += 1;
  if ('name' in f) r += 10;
  if ('length' in f) r += 100;
  if ('call' in f) r += 1000;
  class A { static get g() { return 1; } }
  if ('g' in A) r += 10000;
  var c = function () {}, p = function () {}; p.t = 1; Object.setPrototypeOf(c, p);
  if ('t' in c) r += 100000;
  if (Reflect.has(f, 'x')) r += 1000000;
  if (Object.hasOwn(f, 'length')) r += 10000000;
  if (f.hasOwnProperty('name')) r += 100000000;
  return r;
}"
            )
            .ok(),
            Some(111111111)
        );
    }

    #[test]
    fn dunder_proto_reads_inherited_accessors_on_arrays_and_primitives() {
        assert_eq!(
            Driver::run(
                "function main() {
  var r = 0;
  if ([].__proto__ === Array.prototype) r += 1;
  if (Object.getPrototypeOf([]) === Array.prototype) r += 10;
  if ('x'.__proto__ === String.prototype) r += 100;
  if (Object.getPrototypeOf('x') === String.prototype) r += 1000;
  if ((5).__proto__ === Number.prototype) r += 10000;
  return r;
}"
            )
            .ok(),
            Some(11111)
        );
    }

    #[test]
    fn string_and_number_names_are_read_as_values() {
        let source = r#"function main() {
  var o = { "\u0275prov": 1, '\x41': 2, "q\\w": 3 };
  class K { static "C"() { return 5; } static '\x44' = 6; "e f"() { return 7; } 0x10() { return 8; } "constructor"() { this.made = 9; } }
  var { "\u0045": e, 0x10: n } = { E: 10, 16: 11 };
  var k = new K();
  return [Object.keys(o).join(), K.C(), K.D, k["e f"](), k[16](), k.made, e, n].join(" ");
}"#;
        assert_eq!(Driver::run_to_string(source).unwrap(), "\u{275}prov,A,q\\w 5 6 7 8 9 10 11");
    }

    #[test]
    fn proxies_without_traps_run_target_accessors() {
        let source = r#"function main() {
  class Box { get v() { return this.w * 2; } set v(x) { this.w = x; } }
  var box = new Box(), p = new Proxy(new Proxy(box, {}), {});
  p.v = 4;
  return [p.v, p.w, p["v"], box.w].join(" ");
}"#;
        assert_eq!(Driver::run_to_string(source).unwrap(), "8 4 8 4");
    }

    #[test]
    fn dunder_proto_is_an_accessor_on_object_prototype() {
        assert_eq!(
            Driver::run(
                "function main() {
  var r = 0;
  if (({}).__proto__ === Object.prototype) r += 1;
  if ((function () {}).__proto__ === Function.prototype) r += 10;
  var p = {}; p.__proto__ = null;
  if (Object.getPrototypeOf(p) === null) r += 100;
  var q = {}; q.__proto__ = 5;
  if (Object.getPrototypeOf(q) === Object.prototype) r += 1000;
  var o = { __proto__: Array.prototype };
  if (Object.getPrototypeOf(o) === Array.prototype) r += 10000;
  return r;
}"
            )
            .ok(),
            Some(11111)
        );
    }

    #[test]
    fn proxy_apply_traps_receive_the_receiver_on_every_call_path() {
        assert_eq!(
            Driver::run(
                "function main() {
  var P = new Proxy(function () { return this; }, { apply: function (e, t, n) { return t; } });
  var o = { m: P };
  var a = o.m() === o ? 1 : 0;
  var b = P.call(o) === o ? 10 : 0;
  var c = Reflect.apply(P, o, []) === o ? 100 : 0;
  var d = P.apply(o, []) === o ? 1000 : 0;
  var Q = new Proxy(function (x) { return x + 1; }, { apply: function (e, t, n) { return e.apply(t, n) * 2; } });
  var f = Q(4) === 10 ? 10000 : 0;
  var H = new Proxy(String.prototype.trim, { apply: function (e, t, n) { return e.apply(t, n) + '!'; } });
  var g = H.call(' x ') === 'x!' ? 100000 : 0;
  return a + b + c + d + f + g;
}"
            )
            .ok(),
            Some(111111)
        );
    }

    #[test]
    fn static_field_initializers_see_the_class_as_this() {
        assert_eq!(
            Driver::run(
                "function main() {
  class K {
    static r = () => this.name;
    static s = this.name + '!';
    static q = (function () { return this === undefined; })();
  }
  return (K.r() === 'K' ? 1 : 0) + (K.s === 'K!' ? 10 : 0) + (K.q ? 100 : 0);
}"
            )
            .ok(),
            Some(111)
        );
    }

    #[test]
    fn built_in_constants_are_read_only_in_strict_code() {
        assert_eq!(
            Driver::run(
                "function main() { 'use strict'; var r = 0;
  try { Number.MAX_VALUE = 1; } catch (e) { r += 1; }
  try { Math.PI = 1; } catch (e) { r += 10; }
  return r + (Math.PI > 3 ? 100 : 0) + (Number.MAX_VALUE > 1 ? 1000 : 0); }"
            )
            .ok(),
            Some(1111)
        );
    }

    #[test]
    fn invalid_regex_literals_are_early_errors() {
        assert!(Driver::run("function main() { return /\\p{Foo}/u; }").is_err());
        assert_eq!(Driver::run("function main() { return /\\p{Lu}/u.test('A') ? 1 : 0; }").ok(), Some(1));
    }

    #[test]
    fn class_fields_named_get_set_and_static_take_an_initializer() {
        assert_eq!(
            Driver::run(
                "class K { get = 1; set = 2; static = 3; constructor() { this.get = 4; } }
function main() {
  var k = new K();
  return k.get * 10 + K.name.length;
}"
            )
            .ok(),
            Some(40 + 1)
        );
    }

    #[test]
    fn destructuring_assignment_takes_member_and_undeclared_targets() {
        assert_eq!(
            Driver::run(
                "function main() {
  var b = [1, 2, 3], c = 0, d = 2;
  [b[c], b[d]] = [b[d], b[c]];
  var o = {};
  [o.a, o['b']] = [5, 6];
  var r = 0;
  try { (function () { 'use strict'; ({ x: undeclaredStrict } = { x: 1 }); })(); } catch (e) { r = e instanceof ReferenceError ? 1 : 2; }
  ({ y: sloppyGlobal } = { y: 7 });
  return b[0] * 1000 + b[2] * 100 + o.a * 10 + o.b + r * 10000 + sloppyGlobal * 100000;
}"
            )
            .ok(),
            Some(3156 + 10000 + 700000)
        );
    }

    #[test]
    fn concat_keeps_holes_so_map_skips_them() {
        assert_eq!(
            Driver::run(
                "function main() {
  var a = Array(3).concat(['x', 'y']);
  var calls = 0;
  var m = a.map(function (u) { calls++; return u; });
  var h = 0;
  for (var i = 0; i < 3; i++) if (i in a) h++;
  return calls * 100 + h * 10 + a.length + m.length * 1000;
}"
            )
            .ok(),
            Some(5205)
        );
    }

    #[test]
    fn slice_reads_array_like_receivers() {
        assert_eq!(
            Driver::run(
                "function main() {
  var n = Array.prototype.slice.apply(1, [1, 2]).length;
  var o = { length: 3, 0: 'a', 1: 'b', 2: 'c' };
  var s = Array.prototype.slice.call(o, 1);
  return n * 100 + s.length * 10 + (s[0] === 'b' ? 1 : 0);
}"
            )
            .ok(),
            Some(21)
        );
    }

    #[test]
    fn user_keys_with_double_underscore_prefix_are_listed_and_copied() {
        assert_eq!(
            Driver::run(
                "function main() {
  var src = { __wbindgen_start: 1, plain: 2 };
  var copy = Object.assign({}, src);
  var n = 0;
  for (var k in src) n += 10;
  if (Object.keys(copy).length === 2 && copy.__wbindgen_start === 1) n += 100;
  if (Object.entries(src).length === 2) n += 1000;
  if (Object.getOwnPropertyNames(src).indexOf('__wbindgen_start') >= 0) n += 10000;
  return n;
}"
            )
            .ok(),
            Some(11120)
        );
    }

    #[test]
    fn catch_binds_its_value_in_a_function_with_more_than_255_slots() {
        let mut source = String::from("function main() { var s = 0;");
        for i in 0..300 {
            source.push_str(&format!("var v{i} = {i};"));
        }
        source.push_str("try { throw 41; } catch (e) { s = e + 1; } return s + v299; }");
        assert_eq!(Driver::run(&source).ok(), Some(42 + 299));
    }

    #[test]
    fn object_keys_and_values_see_static_fields_and_string_units() {
        assert_eq!(
            Driver::run(
                "function main() {
  class K { static s = 1; static m() {} static t = 2; }
  var n = Object.keys(K).length + Object.values(K)[1];
  n += Object.keys('ab').length * 10 + (Object.values('ab')[1] === 'b' ? 100 : 0);
  return n;
}"
            )
            .ok(),
            Some(124)
        );
    }

    #[test]
    fn symbol_for_keys_do_not_collide_with_string_names() {
        assert_eq!(
            Driver::run(
                "function main() {
  var o = {};
  Object.defineProperty(o, 'max', { set: function (v) { this[Symbol.for('max')] = v; }, get: function () { return this[Symbol.for('max')]; }, enumerable: true, configurable: true });
  o[Symbol.for('max')] = 5;
  return o.max + Object.keys(o).length + (Symbol.for('max') === Symbol.for('max') ? 10 : 0);
}"
            )
            .ok(),
            Some(16)
        );
    }

    #[test]
    fn arrow_functions_use_the_enclosing_this() {
        assert_eq!(
            Driver::run(
                "function main() {
  var o = { tag: 'O', m: function() { return [1].map(() => (() => this.tag)())[0]; } };
  var s = 0;
  if (o.m() === 'O') s += 1;
  var C = function() { this.v = 5; this.get = () => this.v; };
  if (new C().get() === 5) s += 2;
  var Sub = class extends Object { constructor() { super(); var f = () => this; this.same = f() === this; } };
  if (new Sub().same) s += 4;
  var g = function() { return (() => { 'use strict'; return this && this.tag; })(); };
  if (g.call({ tag: 'G' }) === 'G') s += 8;
  return s;
}"
            )
            .ok(),
            Some(15)
        );
    }

    #[test]
    fn run_declarators_take_one_initializer_each() {
        let r = Driver::run(
            "function main() { var a = 1, b = 2; for (var i = 0, j = 10; i < 3; i++, j--) {} return a * 1000 + b * 100 + i * 10 + (j - 7); }",
        );
        assert_eq!(r.ok(), Some(1230));
    }

    #[test]
    fn run_comma_after_assignment() {
        let r = Driver::run(
            "function main() { var f, g; true ? (f = 1, g = 2) : (f = 3); f = f + 1, g = g + 1; return f * 10 + g; }",
        );
        assert_eq!(r.ok(), Some(23));
    }

    #[test]
    fn run_conditional_ends_before_comma() {
        let r = Driver::run(
            "function main() { var o = { a: false ? 1 : 2, b: true ? 3 : 4 }; var x = (0, true ? 5 : 6, 7); return o.a * 100 + o.b * 10 + x; }",
        );
        assert_eq!(r.ok(), Some(237));
    }

    #[test]
    fn run_for_in_over_a_declared_name() {
        let r = Driver::run(
            "function main() { var o, a = { x: 1, y: 2 }, n = 0; for (o in a) n += a[o]; for (var i = ('x' in a) ? 0 : 1; i < 1; i++) n += 10; return n; }",
        );
        assert_eq!(r.ok(), Some(13));
    }

    #[test]
    fn run_direct_calls_reach_functions_past_index_255() {
        let mut source = String::new();
        for i in 0..300 {
            source.push_str(&format!(
                "function f{i}() {{ return {i}; }}
"
            ));
        }
        source.push_str(
            "function C() { this.v = 7; }
",
        );
        source.push_str(
            "function main() { return f299() * 10 + new C().v; }
",
        );
        assert_eq!(Driver::run(&source).ok(), Some(2997));
    }

    #[test]
    fn run_prototype_methods_added_before_new() {
        let r = Driver::run(
            "function main() { function C() { this.n = 1; } C.prototype.get = function () { return this.n++; }; var c = new C(); c.get(); return c.get() * 10 + c.n; }",
        );
        assert_eq!(r.ok(), Some(23));
    }

    #[test]
    fn run_update_expressions_on_properties_and_globals() {
        let r = Driver::run(
            "function main() { globalThis.g = '4'; (function () { g++; })(); var o = { p: 1 }, a = [5]; var old = o.p++; ++a[0]; return g * 100 + old * 10 + o.p + a[0]; }",
        );
        assert_eq!(r.ok(), Some(518));
    }

    #[test]
    fn run_function_with_more_than_65536_constants() {
        let mut src = String::from("function main() { var o = {}; ");
        for i in 0..70000 {
            src.push_str(&format!("o.p{i} = \"v{i}\"; "));
        }
        src.push_str("return o.p69999.length; }");
        assert_eq!(Driver::run(&src).unwrap(), 6);
    }

    #[test]
    fn run_proxy_traps_for_member_operators() {
        let r = Driver::run(
            "function main() { var n = 0; var p = new Proxy({a: 1}, { get: function(t, k) { n = n + 1; return 40; }, set: function(t, k, v) { n = n + 10; return true; }, has: function(t, k) { return true; }, deleteProperty: function(t, k) { n = n + 100; return true; } }); var v = p.a; p.b = 1; var h = 'zz' in p; delete p.c; return n + v + (h ? 1000 : 0); }",
        );
        assert_eq!(r.unwrap(), 1000 + 40 + 111);
    }

    #[test]
    fn run_weakref_and_finalization_registry() {
        let r = Driver::run(
            "function main() { var t = {}; var w = new WeakRef(t); var fr = new FinalizationRegistry(function() {}); var tok = {}; fr.register(t, 1, tok); var ok = w.deref() === t && fr.unregister(tok) === true && fr.unregister(tok) === false; return ok ? 1 : 0; }",
        );
        assert_eq!(r.unwrap(), 1);
    }

    #[test]
    fn run_method_on_nullish_receiver_throws_type_error() {
        let r = Driver::run(
            "function main() { var n = 0; var z; var nl = null; try { z.get('k'); } catch (e) { if (e.name === 'TypeError' && e.message === \"Cannot read properties of undefined (reading 'get')\") n = n + 1; } try { nl.set('k', 1); } catch (e) { if (e.message === \"Cannot read properties of null (reading 'set')\") n = n + 1; } try { z.has('k'); } catch (e) { n = n + 1; } try { z.push(1); } catch (e) { n = n + 1; } try { z.call(null); } catch (e) { n = n + 1; } return n; }",
        );
        assert_eq!(r.unwrap(), 5);
    }

    #[test]
    fn async_functions_in_default_values_may_await() {
        let r = Driver::run(
            r#"async function a(n, r = async e => { await e }, s = async (x, y) => await y, t = function () { return 1; }) { return n; }
            var o = { async m(r = async e => await e, z) { return z; } };
            function main() {
                var refused = 0;
                ["async function f(a = await 1) {}", "async function f(a = () => await 1) {}", "async function f(a = async e => 1, b = await 2) {}"].forEach(function (text) {
                    try { new Function(text); } catch (e) { refused += e instanceof SyntaxError; }
                });
                var like = Object.create({ 0: "foo" });
                like[1] = 1; like[2] = 2; like.length = 3;
                Array.prototype.copyWithin.call(like, 1, 0);
                return refused * 10 + (!like.hasOwnProperty("0") && like[0] === "foo" && like[1] === "foo" && like[2] === 1);
            }"#,
        );
        assert_eq!(r.unwrap(), 31);
    }

    #[test]
    fn proxies_take_part_in_prototype_checks() {
        let r = Driver::run(
            r#"function main() {
                class A {} class B extends A {}
                var p = new Proxy(Object.create(B.prototype), {}), trapped = new Proxy({}, { getPrototypeOf() { return A.prototype; } });
                var frozen = {};
                return [p instanceof A, p instanceof B, new Proxy(p, {}) instanceof A, trapped instanceof A, !(trapped instanceof B),
                    A.prototype.isPrototypeOf(p), new Proxy([], {}) instanceof Array, !(new Proxy({}, {}) instanceof Array),
                    Reflect.getPrototypeOf(p) === B.prototype, Reflect.isExtensible(frozen), Reflect.preventExtensions(frozen), !Reflect.isExtensible(frozen)
                ].filter(Boolean).length;
            }"#,
        );
        assert_eq!(r.unwrap(), 12);
    }

    #[test]
    fn built_in_iterators_have_their_own_prototypes() {
        let r = Driver::run(
            r#"function main() {
                var I = Symbol.iterator, G = Object.getPrototypeOf, S = Object.prototype.toString, n = 0;
                var made = [[[1].keys(), "Array"], ["ab"[I](), "String"], [new Map().keys(), "Map"], [new Set()[I](), "Set"], ["a".matchAll(/a/g), "RegExp String"]];
                made.forEach(function (one) {
                    var proto = G(one[0]);
                    n += proto.hasOwnProperty("next") && !one[0].hasOwnProperty("next") && proto.next.name === "next" && proto.next.length === 0
                        && G(proto) === Iterator.prototype && S.call(one[0]) === "[object " + one[1] + " Iterator]" && one[0][I]() === one[0];
                });
                if ([...["a", "b"].entries()].join("|") === "0,a|1,b" && [...["x"].keys()].join() === "0" && [..."a\u{1F600}b"].length === 3) n += 10;
                var list = [1], walk = list.values(); walk.next(); list.push(2);
                if (walk.next().value === 2 && walk.next().done && (list.push(3), walk.next().done)) n += 100;
                var like = { get length() { return 2; }, get 0() { return "p"; }, 1: "q" };
                if ([...Array.prototype.values.call(like)].join() === "p,q" && [...new Uint8Array([5, 6]).entries()].join("|") === "0,5|1,6") n += 1000;
                var refused = 0;
                [function () { G([].keys()).next.call(new Map().keys()); }, function () { Array.prototype.keys.call(null); }, function () { Map.prototype.keys.call(new Set); }].forEach(function (f) {
                    try { f(); } catch (e) { refused += e instanceof TypeError; }
                });
                class Sub extends Map {}
                if (refused === 3 && [Array, Map, Set, Promise, RegExp, ArrayBuffer, Sub].every(function (c) { return c[Symbol.species] === c; })) n += 10000;
                return n;
            }"#,
        );
        assert_eq!(r.unwrap(), 11115);
    }

    #[test]
    fn dates_and_objects_convert_in_arithmetic() {
        let r = Driver::run(
            r#"function main() {
                var n = 0, d = new Date(50), o = { valueOf() { return 4; }, toString() { return "s"; } };
                if (d - 1 === 49 && +d === 50 && d < new Date(60) && Number(d) === 50) n += 1;
                if (String(d) === d.toString() && `${d}` === d.toString() && d + 1 === d.toString() + "1") n += 10;
                if (Number(o) === 4 && Math.max(o, 1) === 4 && ~o === -5 && !isNaN(o)) n += 100;
                if (`${o}` === "s" && o + "" === "4" && parseInt({ toString() { return "12px"; } }) === 12) n += 1000;
                return n;
            }"#,
        );
        assert_eq!(r.unwrap(), 1111);
    }

    #[test]
    fn prototypes_name_their_constructor() {
        let r = Driver::run(
            r#"function main() {
                var n = 0, d = new Date(5), e = new TypeError("x");
                if (d.constructor === Date && new d.constructor(7).getTime() === 7) n += 1;
                if ([].constructor === Array && Array.isArray(new [].constructor(3))) n += 10;
                if (e.constructor === TypeError && e.constructor.name === "TypeError" && new Error("y").constructor === Error) n += 100;
                for (var k in d) n += 1000;
                for (var k in [1]) if (k !== "0") n += 1000;
                return n;
            }"#,
        );
        assert_eq!(r.unwrap(), 111);
    }

    #[test]
    fn await_names_a_property_in_async_parameters() {
        let r = Driver::run("async function f({ await: x }, y = x.await) { return y; } function main() { f({ await: { await: 1 } }); return 3; }");
        assert_eq!(r.unwrap(), 3);
    }

    #[test]
    fn errors_take_a_cause() {
        let r = Driver::run_to_string(
            r#"function main() {
                class X extends Error { constructor(m, o) { super(m, o); } }
                var e = new Error("m", { cause: "c" }), x = new X("q", { cause: 3 }), t = TypeError("t", { cause: 1 });
                return [e.message, e.cause, x.message, x.cause, t.message, "cause" in new Error("n", {}), Object.keys(e).includes("cause")].join();
            }"#,
        );
        assert_eq!(r.unwrap(), "m,c,q,3,t,false,false");
    }

    #[test]
    fn well_known_symbols_and_tags_exist() {
        let r = Driver::run_to_string(
            r#"function main() {
                var spread = { length: 1, 0: "s", [Symbol.isConcatSpreadable]: true };
                return [
                    ["asyncIterator", "toPrimitive", "isConcatSpreadable", "matchAll"].every(function (n) { return typeof Symbol[n] === "symbol"; }),
                    [new Map(), new Set(), new WeakMap(), new WeakSet(), Promise.resolve()].map(function (v) { return v[Symbol.toStringTag]; }).join(" "),
                    [1].concat(spread).join(" "), [1, 2, 3].copyWithin(1, 0).join(" "), Object.getOwnPropertyDescriptor("13.7", 1).value,
                    new Date(5)[Symbol.toPrimitive]("number"), Array.from("a1a2".matchAll(/a(.)/g)).map(function (m) { return m[1]; }).join(" "),
                ].join();
            }"#,
        );
        assert_eq!(r.unwrap(), "true,Map Set WeakMap WeakSet Promise,1 s,1 1 2,3,5,1 2");
    }

    #[test]
    fn increment_makes_a_number() {
        let r = Driver::run(
            r#"function main() {
                var n = 0, s = "5", t = "7", b = 1n, o = { valueOf() { return 4; } };
                if (s++ === 5 && s === 6) n += 1;
                if (++t === 8 && --t === 7) n += 10;
                if (b++ === 1n && b === 2n) n += 100;
                if (o++ === 4 && o === 5) n += 1000;
                return n;
            }"#,
        );
        assert_eq!(r.unwrap(), 1111);
    }

    #[test]
    fn in_works_inside_a_for_head() {
        let r = Driver::run(
            r#"function main() {
                var f, a, o = { x: 1 }, n = 0;
                for (f = () => { if ("x" in o) return 1; }, a = [5, 6]["x" in o ? 1 : 0]; n < 1; n++) n += f() + a;
                for (f = true ? "x" in o : 0; n < 20; n++) n += 10;
                return n;
            }"#,
        );
        assert_eq!(r.unwrap(), 30);
    }

    #[test]
    fn run_instanceof_with_nullish_left_operand_is_false() {
        let r = Driver::run(
            "function main() { var u; var n = 0; if ((u instanceof Object) === false) n = n + 1; if ((null instanceof Function) === false) n = n + 2; if ((void 0 instanceof Object) === false) n = n + 4; return n; }",
        );
        assert_eq!(r.unwrap(), 7);
    }

    #[test]
    fn run_closures_have_distinct_identity_and_shared_nested_calls() {
        let r = Driver::run(
            "function main() { var mk = function() { return function() {}; }; var a = mk(); var b = mk(); var n = 0; if (a !== b) n = n + 1; var wm = new WeakMap(); wm.set(a, 'A'); if (wm.get(b) === undefined) n = n + 2; a.x = 1; if (b.x === undefined) n = n + 4; var k = new Function('return 4;'); if (k() === 4) n = n + 8; return n; }",
        );
        assert_eq!(r.unwrap(), 15);
    }

    #[test]
    fn run_catch_parameter_is_fresh_per_catch() {
        let r = Driver::run(
            "function main() { var fs = []; for (var k = 0; k < 2; k++) { try { throw 'a' + k; } catch (d) { fs.push(function () { return d; }); } } return (fs[0]() + fs[1]()) === 'a0a1' ? 1 : 0; }",
        );
        assert_eq!(r.unwrap(), 1);
    }

    #[test]
    fn run_symbols_with_one_description_have_distinct_keys() {
        let r = Driver::run(
            "function main() { var s1 = Symbol('k'); var s2 = Symbol('k'); var o = {}; o[s1] = 'A'; o[s2] = 'B'; var f = function() {}; f[s1] = 'F'; var n = 0; if (o[s1] === 'A') n = n + 1; if (o[s2] === 'B') n = n + 2; if (f[s1] === 'F') n = n + 4; if (s1 !== s2) n = n + 8; if (Object.keys(o).length === 0) n = n + 16; return n; }",
        );
        assert_eq!(r.unwrap(), 31);
    }

    #[test]
    fn run_indirect_eval_declares_globals() {
        let r = Driver::run(
            "function main() { var ev = eval; ev('var zz1 = 3'); var a = typeof zz1 === 'number' ? 1 : 0; (0, eval)('var zz2 = 4'); return a + (typeof zz2 === 'number' ? 2 : 0); }",
        );
        assert_eq!(r.unwrap(), 3);
    }

    #[test]
    fn run_instanceof_non_callable_object_is_false() {
        let r = Driver::run("function main() { var C = {}; return ({}) instanceof C ? 1 : 0; }");
        assert_eq!(r.unwrap(), 0);
    }

    #[test]
    fn run_function_constructor_callable() {
        let r = Driver::run("function main() { var f = Function(\"return 42\"); return f(); }");
        assert!(r.is_ok(), "Function() should succeed: {:?}", r);
        assert_eq!(r.unwrap(), 42, "Function(\"return 42\")() should return 42");
    }

    #[test]
    fn run_new_function_constructor_callable() {
        let r = Driver::run("function main() { var f = new Function(\"return 42\"); return f(); }");
        assert!(r.is_ok(), "new Function() should succeed: {:?}", r);
        assert_eq!(r.unwrap(), 42, "new Function(\"return 42\")() should return 42");
    }

    #[test]
    fn run_array_constructor_callable() {
        let r = Driver::run(
            "function main() { var a = Array(4); a[0] = 10; return a.length === 4 && a[0] === 10 ? 1 : 0; }",
        );
        assert!(r.is_ok(), "Array(4) should succeed: {:?}", r);
        assert_eq!(r.unwrap(), 1, "Array(n) creates array of length n");
    }

    #[test]
    fn run_is_html_dda_callable_returns_null() {
        let r = Driver::run_with_timeout_and_cancel(
            "function main() { return $262.IsHTMLDDA() === null ? 1 : 0; }",
            None,
            false,
            true,
        );
        assert!(
            r.is_ok(),
            "IsHTMLDDA() should be callable and return null: {:?}",
            r
        );
        assert_eq!(r.unwrap(), 1, "IsHTMLDDA() must return null");
    }

    #[test]
    fn jit_parity_simple_arithmetic() {
        let source = "function main() { return 10 + 32; }";
        let interp = Driver::run_with_host(&crate::host::CliHost, source, false, false, false);
        let jit = Driver::run_with_host(&crate::host::CliHost, source, false, true, false);
        assert!(interp.is_ok(), "interpreter: {:?}", interp);
        assert!(jit.is_ok(), "jit: {:?}", jit);
        assert_eq!(interp.unwrap(), jit.unwrap(), "jit must match interpreter");
    }

    #[test]
    fn jit_parity_loop_sum() {
        let source = "function main() { var sum = 0; for (var i = 1; i <= 100; i++) { sum += i; } return sum; }";
        let interp = Driver::run_with_host(&crate::host::CliHost, source, false, false, false);
        let jit = Driver::run_with_host(&crate::host::CliHost, source, false, true, false);
        assert!(interp.is_ok(), "interpreter: {:?}", interp);
        assert!(jit.is_ok(), "jit: {:?}", jit);
        assert_eq!(interp.unwrap(), jit.unwrap(), "jit must match interpreter");
    }

    #[test]
    fn jit_parity_pow() {
        let source = "function main() { return 2 ** 10; }";
        let interp = Driver::run_with_host(&crate::host::CliHost, source, false, false, false);
        let jit = Driver::run_with_host(&crate::host::CliHost, source, false, true, false);
        assert!(interp.is_ok(), "interpreter: {:?}", interp);
        assert!(jit.is_ok(), "jit: {:?}", jit);
        assert_eq!(interp.unwrap(), jit.unwrap(), "jit must match interpreter");
    }
}

#[cfg(test)]
mod callee_name_tests {
    use super::*;

    fn callee_message(source: &str) -> String {
        match Driver::run(source) {
            Err(DriverError::Diagnostic { diagnostics, .. }) => diagnostics[0].message.clone(),
            other => panic!("expected a diagnostic, got {other:?}"),
        }
    }

    #[test]
    fn not_a_function_names_the_callee_source_text() {
        let message = callee_message(
            "function main() {
  var o = { a: {} };
  o.a.b();
  return 0;
}",
        );
        assert!(message.contains("o.a.b is not a function"), "{message}");
    }

    #[test]
    fn not_a_function_names_an_identifier_callee() {
        let message = callee_message(
            "function main() {
  var f = 3;
  f();
  return 0;
}",
        );
        assert!(message.contains("f is not a function"), "{message}");
    }

    #[test]
    fn not_a_function_names_optional_and_conditional_callees() {
        let message = callee_message(
            "function main() {
  var o = { k: 1 };
  var f = 3;
  var c = true;
  (c ? f : 0)();
  return 0;
}",
        );
        assert!(message.contains("(intermediate value) is not a function"), "{message}");
        let message = callee_message(
            "function main() {
  var o = {};
  o?.k();
  return 0;
}",
        );
        assert!(message.contains("o.k is not a function"), "{message}");
    }
}

#[cfg(test)]
mod bound_construct_tests {
    use super::*;

    #[test]
    fn new_on_a_bound_function_inherits_the_target_prototype() {
        assert_eq!(
            Driver::run(
                "function main() {
  function G(a) { this.a = a; }
  G.prototype.hello = function () { return this.a + 1; };
  var X = [4];
  var inst = new (Function.prototype.bind.apply(G, [null].concat(X)))();
  var other = new (G.bind(null, 9))();
  return inst.hello() * 100 + other.hello() + (inst instanceof G ? 1000 : 0);
}"
            )
            .ok(),
            Some(5 * 100 + 10 + 1000)
        );
    }
}

#[cfg(test)]
mod with_accessor_tests {
    use super::*;

    #[test]
    fn with_reads_a_getter_on_the_object_through_its_accessor() {
        assert_eq!(
            Driver::run(
                "function main() {
  var x = 11;
  var m = {};
  Object.defineProperty(m, 'A', { enumerable: true, get: function () { return x; } });
  var seen = 0;
  with (m) { seen = A; }
  return seen;
}"
            )
            .ok(),
            Some(11)
        );
    }
}

#[cfg(test)]
mod error_stack_tests {
    use super::*;

    #[test]
    fn constructed_errors_carry_a_stack_naming_their_call_site() {
        assert_eq!(
            Driver::run(
                "function main() {
  function make() { return new TypeError('bad'); }
  var e = make();
  var ok = typeof e.stack === 'string' && e.stack.indexOf('TypeError: bad') === 0 && e.stack.indexOf('    at make') > 0;
  return ok ? 1 : 0;
}"
            )
            .ok(),
            Some(1)
        );
    }

    #[test]
    fn subclass_and_reflect_construct_errors_have_stacks() {
        assert_eq!(
            Driver::run(
                "function main() {
  class MyErr extends Error { constructor(m) { super(m); this.name = 'MyErr'; } }
  var a = new MyErr('boom');
  var b = Reflect.construct(RangeError, ['r']);
  var ok = a.stack.indexOf('Error: boom') === 0 && a.stack.indexOf('    at ') > 0 && b.stack.indexOf('RangeError: r') === 0;
  return ok ? 1 : 0;
}"
            )
            .ok(),
            Some(1)
        );
    }

    #[test]
    fn capture_stack_trace_gives_an_object_a_stack() {
        assert_eq!(
            Driver::run(
                "function main() {
  var target = { name: 'Custom', message: 'm' };
  function where() { Error.captureStackTrace(target); }
  where();
  var ok = target.stack.indexOf('Custom: m') === 0 && target.stack.indexOf('    at where') > 0;
  return ok ? 1 : 0;
}"
            )
            .ok(),
            Some(1)
        );
    }
}

#[cfg(test)]
mod wide_rethrow_tests {
    use super::*;

    #[test]
    fn rethrow_after_finally_reads_a_slot_past_255() {
        let mut source = String::from("function main() {\n");
        for i in 0..300 {
            source.push_str(&format!("  var v{i} = {i};\n"));
        }
        source.push_str("  var caught = 0;\n  try { try { throw 42; } finally { v0 = 1; } } catch (e) { caught = e; }\n  return caught + v299;\n}\n");
        assert_eq!(Driver::run(&source).ok(), Some(42 + 299));
    }
}

#[cfg(test)]
mod class_scope_tests {
    use super::*;

    #[test]
    fn a_class_declared_in_a_function_does_not_leak_to_global() {
        assert_eq!(
            Driver::run(
                "function main() {
  (function () { class leakedClass {} })();
  return typeof leakedClass === 'undefined' ? 1 : 0;
}"
            )
            .ok(),
            Some(1)
        );
    }
}

#[cfg(test)]
mod arrow_name_binding_tests {
    use super::*;

    #[test]
    fn an_arrow_named_by_its_property_sees_the_outer_binding() {
        assert_eq!(
            Driver::run(
                "function main() {
  var A = 42;
  var o = { A: () => A };
  const g = 5;
  const h = { g: () => g };
  return (o.A() === 42 && h.g() === 5) ? 1 : 0;
}"
            )
            .ok(),
            Some(1)
        );
    }
}

#[cfg(test)]
mod named_function_expression_tests {
    use super::*;

    #[test]
    fn a_named_function_expression_refers_to_itself_and_outer_bindings() {
        assert_eq!(
            Driver::run(
                "function main() {
  var base = 1;
  var y = function z() { return z; };
  var same = y() === y ? 1 : 0;
  var fact = function f(n) { return n <= 0 ? base : n * f(n - 1); };
  var inner = function g() { var h = () => g; return h() === g; };
  return same * 100 + fact(4) * 10 + (inner() ? 1 : 0);
}"
            )
            .ok(),
            Some(100 + 240 + 1)
        );
    }

    #[test]
    fn assigning_a_named_function_expression_name_is_ignored_or_throws_in_strict_code() {
        assert_eq!(
            Driver::run(
                "function main() {
  var s = function q() { q = 5; return typeof q; };
  var t = function r() { 'use strict'; try { r = 1; return 0; } catch (e) { return e.name === 'TypeError' ? 1 : 0; } };
  return (s() === 'function' ? 10 : 0) + t();
}"
            )
            .ok(),
            Some(11)
        );
    }
}

#[cfg(test)]
mod logical_assign_stack_tests {
    use super::*;

    #[test]
    fn a_logical_assignment_statement_leaves_the_stack_balanced() {
        assert_eq!(
            Driver::run(
                "function main() {
  class B { constructor(o) { this.o = o; } }
  class D extends B { constructor(e) { e.k ??= (x => x); super(e); } }
  var ok = (new D({}) instanceof D ? 1 : 0) + (new D({ k: 1 }) instanceof D ? 1 : 0);
  var built = [1].map(() => new D({}))[0];
  var call = (function (f) { return f(); })(() => new D({}));
  var o = {};
  var v = (o.a ??= 3) + (o['b'] ||= 4) + (o.c &&= 5);
  var w = o.a + o.b;
  return ok * 1000 + (built instanceof D ? 100 : 0) + (call instanceof D ? 10 : 0) + (v === 3 + 4 + undefined ? 0 : 99) + w * 0;
}"
            )
            .ok(),
            Some(2 * 1000 + 100 + 10 + 99)
        );
    }
}

#[cfg(test)]
mod function_name_tests {
    use super::*;

    #[test]
    fn function_name_is_read_only_and_class_members_still_define_it() {
        assert_eq!(
            Driver::run(
                "function main() {
  function f() {}
  f.name = 'x';
  var sloppyKept = f.name === 'f' ? 1 : 0;
  var strictThrows = (function () { 'use strict'; try { f.name = 'y'; return 0; } catch (e) { return e.name === 'TypeError' ? 1 : 0; } })();
  Object.defineProperty(f, 'name', { value: 'renamed' });
  class C { static name = 'S'; }
  class D { static name() { return 1; } }
  var expr = function named() {};
  var ok = sloppyKept + strictThrows * 10 + (f.name === 'renamed' ? 100 : 0) + (C.name === 'S' ? 1000 : 0) + (typeof D.name === 'function' ? 10000 : 0) + (expr.name === 'named' ? 100000 : 0);
  return ok;
}"
            )
            .ok(),
            Some(1 + 10 + 100 + 1000 + 10000 + 100000)
        );
    }
}

#[cfg(test)]
mod function_prototype_name_tests {
    use super::*;

    #[test]
    fn function_prototype_has_its_own_read_only_name() {
        assert_eq!(
            Driver::run(
                "function main() {
  var own = Object.prototype.hasOwnProperty.call(Function.prototype, 'name') ? 1 : 0;
  var threw = (function () { 'use strict'; try { Object.create(Function.prototype).name = 'x'; return 0; } catch (e) { return e.name === 'TypeError' ? 1 : 0; } })();
  return own * 10 + threw;
}"
            )
            .ok(),
            Some(11)
        );
    }
}

#[cfg(test)]
mod tagged_template_tests {
    use super::*;

    #[test]
    fn a_tag_gets_the_strings_and_the_values() {
        assert_eq!(
            Driver::run(
                r#"function main() {
  function tag(strings) { return { strings: strings, values: Array.prototype.slice.call(arguments, 1) }; }
  function once(n) { return tag`a${n}\n${{ b: '}' }.b}c`; }
  var one = once(1), two = once(2);
  var ok = 0;
  if (one.strings === two.strings) ok += 1;
  if (one.strings.length === 3 && one.strings[1] === '\n' && one.strings.raw[1] === '\\n') ok += 10;
  if (one.values[0] === 1 && two.values[0] === 2 && one.values[1] === '}') ok += 100;
  if (String.raw`x\n${7}` === 'x\\n7') ok += 1000;
  if (tag`\u`.strings[0] === undefined) ok += 10000;
  var holder = { v: 5, tag: function () { return this.v; } };
  if (holder.tag`x` === 5) ok += 100000;
  if (`a${[1, 2].map(function (n) { return `<${n}>`; }).join('')}` === 'a<1><2>') ok += 1000000;
  return ok;
}"#
            )
            .ok(),
            Some(1111111)
        );
    }
}
