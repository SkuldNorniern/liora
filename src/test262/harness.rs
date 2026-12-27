use crate::test262::TestStatus;
use crate::test262::metadata::{TestMetadata, parse_frontmatter};
use crate::test262::modules::{self, Failure, ImportQueue};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Debug)]
pub struct TestResult {
    pub path: String,
    pub status: TestStatus,
    pub message: Option<String>,
}

const MINIMAL_HARNESS: &str = r#"
function Test262Error(message) {
  this.name = "Test262Error";
  this.message = message || "";
}
Test262Error.prototype.toString = function () {
  return "Test262Error: " + this.message;
};
function assert(mustBeTrue, message) {
  if (mustBeTrue === true) return;
  if (message === undefined) message = 'Expected true but got ' + String(mustBeTrue);
  throw new Test262Error(message);
}
assert._isSameValue = function (a, b) {
  if (a === b) return a !== 0 || 1 / a === 1 / b;
  return a !== a && b !== b;
};
assert._toString = function (value) {
  if (value === null) return "null";
  if (value === undefined) return "undefined";
  return String(value);
};
assert.sameValue = function (actual, expected, message) {
  if (assert._isSameValue(actual, expected)) return;
  if (message === undefined) message = '';
  else message = message + ' ';
  message = message + 'Expected SameValue(' + assert._toString(actual) + ', ' + assert._toString(expected) + ') to be true';
  throw new Test262Error(message);
};
assert.notSameValue = function (actual, unexpected, message) {
  if (!assert._isSameValue(actual, unexpected)) return;
  if (message === undefined) message = '';
  else message = message + ' ';
  message = message + 'Expected SameValue(' + assert._toString(actual) + ', ' + assert._toString(unexpected) + ') to be false';
  throw new Test262Error(message);
};
assert.throws = function (expectedErrorConstructor, func, message) {
  var expectedName, actualName;
  if (typeof func !== "function") {
    throw new Test262Error('assert.throws requires two arguments: the error constructor and a function to run');
  }
  if (message === undefined) {
    message = '';
  } else {
    message += ' ';
  }

  try {
    func();
  } catch (thrown) {
    if (typeof thrown !== 'object' || thrown === null) {
      throw new Test262Error(message + 'Thrown value was not an object!');
    }
    if (thrown.constructor !== expectedErrorConstructor) {
      expectedName = expectedErrorConstructor && expectedErrorConstructor.name;
      actualName = thrown && thrown.constructor && thrown.constructor.name;
      if (expectedName === actualName) {
        throw new Test262Error(message + 'Expected a ' + expectedName + ' but got a different error constructor with the same name');
      }
      throw new Test262Error(message + 'Expected a ' + expectedName + ' but got a ' + actualName);
    }
    return;
  }

  throw new Test262Error(message + 'Expected a ' + expectedErrorConstructor.name + ' to be thrown but no exception was thrown at all');
};
function $DONOTEVALUATE() {
  throw "Test262: This statement should not be evaluated.";
}
"#;

const HARNESS_FILES: &[&str] = &["sta.js", "assert.js"];

fn resolve_harness_dir(root: &Path) -> Option<std::path::PathBuf> {
    let direct = root.join("harness");
    if direct.is_dir() {
        return Some(direct);
    }
    let tmp_harness = root.join("tmp").join("harness");
    if tmp_harness.is_dir() {
        return Some(tmp_harness);
    }
    None
}

fn load_harness_from_dir(root: &Path) -> Option<String> {
    let harness_dir = resolve_harness_dir(root)?;
    let mut out = String::new();
    for name in HARNESS_FILES {
        let path = harness_dir.join(name);
        let mut content = std::fs::read_to_string(&path).ok()?;
        if name == &"sta.js" {
            content = content.replace(
                "this.message = message || \"\";",
                "this.name = \"Test262Error\"; this.message = message || \"\";",
            );
        }
        out.push_str(&content);
        out.push('\n');
    }
    Some(out)
}

fn load_harness(root: Option<&Path>) -> String {
    if let Some(r) = root
        && let Some(h) = load_harness_from_dir(r)
    {
        return h;
    }
    MINIMAL_HARNESS.to_string()
}

fn load_include(root: &Path, name: &str) -> Option<String> {
    let path = resolve_harness_dir(root)?.join(name);
    std::fs::read_to_string(&path).ok()
}

fn parse_frontmatter_block(source: &str) -> Option<&str> {
    let start = source.find("/*---")?;
    let end = source.find("---*/")?;
    if end <= start {
        return None;
    }
    Some(&source[start + 5..end])
}

fn parse_define_list_item(item: &str) -> Option<String> {
    let without_comment = item.split('#').next().unwrap_or("").trim();
    if without_comment.is_empty() {
        return None;
    }
    let value = without_comment.trim_matches('"').trim_matches('\'').trim();
    if value.is_empty() {
        return None;
    }
    Some(value.to_string())
}

fn parse_include_defines(source: &str) -> Vec<String> {
    let Some(frontmatter) = parse_frontmatter_block(source) else {
        return Vec::new();
    };

    let mut defines = Vec::new();
    let mut in_defines = false;

    for line in frontmatter.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if in_defines {
            if trimmed.starts_with('-') {
                if let Some(name) = parse_define_list_item(trimmed.trim_start_matches('-').trim()) {
                    defines.push(name);
                }
                continue;
            }
            in_defines = false;
        }

        if trimmed.starts_with("defines:") {
            let rest = trimmed.trim_start_matches("defines:").trim();
            if rest.is_empty() {
                in_defines = true;
            } else {
                let list = rest.trim_start_matches('[').trim_end_matches(']').trim();
                for item in list.split(',') {
                    if let Some(name) = parse_define_list_item(item) {
                        defines.push(name);
                    }
                }
            }
        }
    }

    defines
}

fn is_js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '$' || first == '_' || first.is_ascii_alphabetic()) {
        return false;
    }
    chars.all(|c| c == '$' || c == '_' || c.is_ascii_alphanumeric())
}

fn parse_include_function_names(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in source.lines() {
        let mut rest = if let Some(rest) = line.strip_prefix("function ") {
            rest
        } else {
            continue;
        };
        if let Some(after_star) = rest.strip_prefix('*') {
            rest = after_star.trim_start();
        }
        let end = rest
            .find(|c: char| !(c == '$' || c == '_' || c.is_ascii_alphanumeric()))
            .unwrap_or(rest.len());
        if end == 0 {
            continue;
        }
        let name = &rest[..end];
        if is_js_identifier(name) && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn append_include_to_prelude(prelude: &mut String, name: &str, content: &str) {
    prelude.push_str(content);
    prelude.push('\n');
    for define in parse_include_defines(content) {
        if is_js_identifier(&define) {
            prelude.push_str("if (typeof ");
            prelude.push_str(&define);
            prelude.push_str(" !== \"undefined\") { globalThis.");
            prelude.push_str(&define);
            prelude.push_str(" = ");
            prelude.push_str(&define);
            prelude.push_str("; }\n");
        }
    }
    for function_name in parse_include_function_names(content) {
        prelude.push_str("globalThis.");
        prelude.push_str(&function_name);
        prelude.push_str(" = ");
        prelude.push_str(&function_name);
        prelude.push_str(";\n");
    }
    if name == "propertyHelper.js" {
        prelude.push_str("globalThis.__isArray = Array.isArray;\n");
        prelude.push_str("globalThis.__defineProperty = Object.defineProperty;\n");
        prelude
            .push_str("globalThis.__getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;\n");
        prelude.push_str("globalThis.__getOwnPropertyNames = Object.getOwnPropertyNames;\n");
        prelude
            .push_str("globalThis.__join = Function.prototype.call.bind(Array.prototype.join);\n");
        prelude
            .push_str("globalThis.__push = Function.prototype.call.bind(Array.prototype.push);\n");
        prelude.push_str("globalThis.__hasOwnProperty = Function.prototype.call.bind(Object.prototype.hasOwnProperty);\n");
        prelude.push_str("globalThis.__propertyIsEnumerable = Function.prototype.call.bind(Object.prototype.propertyIsEnumerable);\n");
        prelude.push_str("globalThis.nonIndexNumericPropertyName = Math.pow(2, 32) - 1;\n");
    }
}

fn extract_test_body(source: &str) -> &str {
    if let Some(end) = source.find("---*/") {
        source[end + 5..].trim_start()
    } else {
        source.trim_start()
    }
}

fn has_raw_flag(meta: Option<&TestMetadata>) -> bool {
    meta.map(|m| m.flags.iter().any(|f| f == "raw"))
        .unwrap_or(false)
}

fn has_only_strict_flag(meta: Option<&TestMetadata>) -> bool {
    meta.map(|m| m.flags.iter().any(|f| f == "onlyStrict"))
        .unwrap_or(false)
}

fn needs_strict_rerun(meta: Option<&TestMetadata>) -> bool {
    let m = match meta {
        Some(x) => x,
        None => return true,
    };
    !m.flags
        .iter()
        .any(|f| f == "module" || f == "onlyStrict" || f == "noStrict" || f == "raw")
}

fn has_async_flag(meta: Option<&TestMetadata>) -> bool {
    meta.map(|m| m.flags.iter().any(|f| f == "async"))
        .unwrap_or(false)
}

fn build_prelude(root: Option<&Path>, meta: Option<&TestMetadata>) -> (String, bool) {
    let harness = load_harness(root);
    let mut prelude = String::new();
    if has_only_strict_flag(meta) {
        prelude.push_str("\"use strict\";\n");
    }
    prelude.push_str(&harness);
    prelude.push('\n');
    prelude.push_str("globalThis.assert = assert;\n");
    prelude.push_str("globalThis.isSameValue = assert._isSameValue;\n");
    let mut includes_ok = true;
    if let (Some(r), Some(m)) = (root, meta) {
        let doneprint_already_included = m
            .includes
            .iter()
            .any(|inc| inc.trim().trim_matches('"').trim_matches('\'') == "doneprintHandle.js");
        for inc in &m.includes {
            let name = inc.trim().trim_matches('"').trim_matches('\'');
            if let Some(content) = load_include(r, name) {
                append_include_to_prelude(&mut prelude, name, &content);
            } else {
                includes_ok = false;
            }
        }

        if has_async_flag(Some(m)) && !doneprint_already_included {
            if let Some(content) = load_include(r, "doneprintHandle.js") {
                append_include_to_prelude(&mut prelude, "doneprintHandle.js", &content);
            } else {
                includes_ok = false;
            }
        }
    }

    (prelude, includes_ok)
}

/// Early errors of the test as the script it is, before it is wrapped in the
/// runner's entry function (where e.g. a top-level `return` would be legal).
fn script_early_error(body: &str, prelude: &str) -> Option<String> {
    if body.contains("function main(") {
        return None;
    }
    let source = format!("{prelude}
{body}");
    let script = crate::frontend::Parser::new(&source).parse().ok()?;
    crate::frontend::check_early_errors(&script)
        .err()
        .and_then(|errors| errors.first().map(|e| e.to_string()))
}

fn early_outcome(message: String, negative: Option<&crate::test262::metadata::NegativeMeta>) -> RunOutcome {
    match negative {
        Some(neg) if error_matches_negative(&message, neg) => RunOutcome::Pass,
        Some(neg) => RunOutcome::Fail(format!("expected error type '{}', got: {}", neg.error_type, message)),
        None => RunOutcome::Fail(message),
    }
}

/// The source of a test: the harness and the test body, run as one classic
/// script, so its declarations are global as in other engines.
fn wrap_test(body: &str, prelude: &str) -> String {
    format!("{}{}", prelude, body)
}

const TEST262_TIMEOUT: Duration = Duration::from_secs(10);

enum RunOutcome {
    Pass,
    Fail(String),
    Timeout,
}

const THREAD_JOIN_TIMEOUT: Duration = Duration::from_millis(250);

const TEST_THREAD_STACK_SIZE: usize = 64 * 1024 * 1024;

fn phase_matches(phase: &str, before_evaluation: bool) -> bool {
    match phase {
        "parse" | "resolution" => before_evaluation,
        _ => !before_evaluation,
    }
}

fn error_matches_negative(msg: &str, neg: &crate::test262::metadata::NegativeMeta) -> bool {
    if neg.error_type.is_empty() {
        return true;
    }
    msg.contains(&neg.error_type)
        || (neg.error_type == "SyntaxError"
            && (msg.contains("LIORA-PARSE") || msg.contains("LIORA-EARLY")))
        || (neg.error_type == "ReferenceError" && msg.contains("undefined variable"))
}

/// Collects what a test prints; async tests report through `$DONE`
/// (doneprintHandle.js) printing `Test262:AsyncTestComplete` or
/// `Test262:AsyncTestFailure:<reason>` once the job queue has run.
#[derive(Default)]
struct CaptureHost {
    lines: std::cell::RefCell<Vec<String>>,
    imports: ImportQueue,
}

impl crate::host::HostHooks for CaptureHost {
    fn print(&self, args: &[&str]) {
        self.lines.borrow_mut().push(args.join(" "));
    }
    fn import_module(&self, specifier: &str, referrer: &str, request: crate::host::ImportRequestId) -> bool {
        self.import_module_typed(specifier, referrer, request, "")
    }
    fn import_module_typed(&self, specifier: &str, referrer: &str, request: crate::host::ImportRequestId, kind: &str) -> bool {
        self.imports.0.borrow_mut().push(modules::DynamicImport {
            kind: kind.to_string(),
            specifier: specifier.to_string(),
            referrer: referrer.to_string(),
            request,
        });
        true
    }
}

fn async_outcome(lines: &[String]) -> Result<(), String> {
    for line in lines {
        if line.starts_with("Test262:AsyncTestComplete") {
            return Ok(());
        }
        if let Some(reason) = line.strip_prefix("Test262:AsyncTestFailure:") {
            return Err(reason.to_string());
        }
    }
    let printed: Vec<&str> = lines.iter().map(String::as_str).take(5).collect();
    if printed.is_empty() {
        Err("async test did not call $DONE".to_string())
    } else {
        Err(format!("async test did not call $DONE (printed: {})", printed.join(" | ")))
    }
}

fn run_one(
    wrapped: &str,
    negative: Option<&crate::test262::metadata::NegativeMeta>,
    test262_mode: bool,
    is_async: bool,
    module: Option<&Path>,
    test_path: &Path,
) -> RunOutcome {
    let wrapped = wrapped.to_string();
    let is_module = module.is_some();
    let module = module.map(Path::to_path_buf);
    let test_path = test_path.to_path_buf();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_clone = Arc::clone(&cancel);
    let (tx, rx) = mpsc::channel();
    let handle = thread::Builder::new()
        .stack_size(TEST_THREAD_STACK_SIZE)
        .spawn(move || {
            let host = CaptureHost::default();
            let mut realm = crate::realm::Realm::new();
            if test262_mode {
                realm.enable_test262();
            }
            realm.set_interrupt_flag(Some(Arc::clone(&cancel_clone)));
            let result = realm
                .run_script(&host, &wrapped)
                .map_err(Failure::runtime)
                .and_then(|()| match &module {
                    Some(entry) => modules::run_module(&mut realm, &host, &host.imports, entry),
                    None => modules::pump_imports(&mut realm, &host, &host.imports, &test_path),
                })
                .map(|()| 0i64);
            let lines = host.lines.take();
            let result = result.and_then(|value| {
                if is_async {
                    async_outcome(&lines).map(|_| value).map_err(|message| Failure { message, before_evaluation: false })
                } else {
                    Ok(value)
                }
            });
            let _ = tx.send(result);
        })
        .expect("spawn test thread");

    match rx.recv_timeout(TEST262_TIMEOUT) {
        Ok(Ok(_)) => {
            let _ = handle.join();
            if negative.is_some() {
                RunOutcome::Fail("expected error but test passed".to_string())
            } else {
                RunOutcome::Pass
            }
        }
        Ok(Err(failure)) => {
            let _ = handle.join();
            let msg = failure.message;
            if msg.contains("infinite loop detected") || msg.contains("cancelled") {
                RunOutcome::Timeout
            } else if let Some(neg) = negative {
                let phase_ok = !is_module || phase_matches(&neg.phase, failure.before_evaluation);
                if !phase_ok {
                    RunOutcome::Fail(format!("expected the error in the {} phase, got: {}", neg.phase, msg))
                } else if error_matches_negative(&msg, neg) {
                    RunOutcome::Pass
                } else {
                    RunOutcome::Fail(format!(
                        "expected error type '{}', got: {}",
                        neg.error_type, msg
                    ))
                }
            } else {
                RunOutcome::Fail(msg)
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancel.store(true, Ordering::SeqCst);
            let _ = rx.recv_timeout(THREAD_JOIN_TIMEOUT);
            if handle.is_finished() {
                let _ = handle.join();
            }
            RunOutcome::Timeout
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            if handle.is_finished() {
                let _ = handle.join();
            }
            RunOutcome::Fail("test thread disconnected".to_string())
        }
    }
}

pub fn run_test(test_path: &Path, test262_root: Option<&Path>) -> TestResult {
    let full_path = if test_path.is_absolute() || test_path.exists() {
        test_path.to_path_buf()
    } else if let Some(root) = test262_root {
        root.join(test_path)
    } else {
        test_path.to_path_buf()
    };
    let source = match std::fs::read_to_string(&full_path) {
        Ok(s) => s,
        Err(e) => {
            return TestResult {
                path: test_path.to_string_lossy().to_string(),
                status: TestStatus::HarnessError,
                message: Some(format!("read error: {}", e)),
            };
        }
    };

    let meta = parse_frontmatter(&source);
    let is_async = has_async_flag(meta.as_ref());
    let body = extract_test_body(&source);
    let use_harness = test262_root.is_some() && !has_raw_flag(meta.as_ref());

    let (prelude, includes_ok) = if use_harness {
        build_prelude(test262_root, meta.as_ref())
    } else {
        (load_harness(None), true)
    };

    if use_harness && !includes_ok {
        return TestResult {
            path: test_path.to_string_lossy().to_string(),
            status: TestStatus::HarnessError,
            message: Some("missing required harness include".to_string()),
        };
    }

    let is_module = meta.as_ref().is_some_and(|m| m.flags.iter().any(|f| f == "module"));
    let absolute = std::fs::canonicalize(&full_path).unwrap_or_else(|_| full_path.clone());
    let raw = has_raw_flag(meta.as_ref());
    let wrapped = if is_module { prelude.clone() } else if raw { source.clone() } else { wrap_test(body, &prelude) };
    let early = if is_module || raw { None } else { script_early_error(body, &prelude) };
    let outcome = match early {
        Some(message) => early_outcome(message, meta.as_ref().and_then(|m| m.negative.as_ref())),
        None => run_one(
            &wrapped,
            meta.as_ref().and_then(|m| m.negative.as_ref()),
            test262_root.is_some(),
            is_async,
            is_module.then_some(absolute.as_path()),
            &absolute,
        ),
    };

    if matches!(outcome, RunOutcome::Pass) && needs_strict_rerun(meta.as_ref()) {
        let (base_prelude, strict_includes_ok) = if use_harness {
            build_prelude(test262_root, meta.as_ref())
        } else {
            (load_harness(None), true)
        };
        if use_harness && !strict_includes_ok {
            return TestResult {
                path: test_path.to_string_lossy().to_string(),
                status: TestStatus::HarnessError,
                message: Some("missing required harness include".to_string()),
            };
        }
        let strict_prelude = format!("\"use strict\";\n{}", base_prelude);
        let strict_wrapped = wrap_test(body, &strict_prelude);
        let strict_outcome = match script_early_error(body, &strict_prelude) {
            Some(message) => early_outcome(message, meta.as_ref().and_then(|m| m.negative.as_ref())),
            None => run_one(
                &strict_wrapped,
                meta.as_ref().and_then(|m| m.negative.as_ref()),
                test262_root.is_some(),
                is_async,
                None,
                &absolute,
            ),
        };
        if !matches!(strict_outcome, RunOutcome::Pass) {
            return TestResult {
                path: test_path.to_string_lossy().to_string(),
                status: match strict_outcome {
                    RunOutcome::Timeout => TestStatus::Timeout,
                    _ => TestStatus::Fail,
                },
                message: match strict_outcome {
                    RunOutcome::Fail(m) => Some(m),
                    _ => Some("strict mode rerun failed".to_string()),
                },
            };
        }
    }

    match outcome {
        RunOutcome::Pass => TestResult {
            path: test_path.to_string_lossy().to_string(),
            status: TestStatus::Pass,
            message: None,
        },
        RunOutcome::Timeout => TestResult {
            path: test_path.to_string_lossy().to_string(),
            status: TestStatus::Timeout,
            message: Some(format!("timeout ({}s)", TEST262_TIMEOUT.as_secs())),
        },
        RunOutcome::Fail(msg) => TestResult {
            path: test_path.to_string_lossy().to_string(),
            status: TestStatus::Fail,
            message: Some(msg),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::parse_include_function_names;

    #[test]
    fn include_functions_skip_nested_declarations() {
        let source = "function top(a) {}\nconst o = {\n    m() {\n        function nested() {}\n    }\n};\n";
        assert_eq!(parse_include_function_names(source), vec!["top".to_string()]);
    }
}
