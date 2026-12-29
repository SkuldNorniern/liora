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

fn load_harness_from_dir(root: &Path) -> Option<Vec<String>> {
    let harness_dir = resolve_harness_dir(root)?;
    HARNESS_FILES
        .iter()
        .map(|name| std::fs::read_to_string(harness_dir.join(name)).ok())
        .collect()
}

fn load_harness(root: Option<&Path>) -> Vec<String> {
    if let Some(r) = root
        && let Some(h) = load_harness_from_dir(r)
    {
        return h;
    }
    vec![MINIMAL_HARNESS.to_string()]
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

fn build_prelude(root: Option<&Path>, meta: Option<&TestMetadata>) -> (Vec<String>, bool) {
    let mut scripts = load_harness(root);
    let mut includes_ok = true;
    if let (Some(r), Some(m)) = (root, meta) {
        let doneprint_already_included = m
            .includes
            .iter()
            .any(|inc| inc.trim().trim_matches('"').trim_matches('\'') == "doneprintHandle.js");
        for inc in &m.includes {
            let name = inc.trim().trim_matches('"').trim_matches('\'');
            if let Some(content) = load_include(r, name) {
                scripts.push(content);
            } else {
                includes_ok = false;
            }
        }

        if has_async_flag(Some(m)) && !doneprint_already_included {
            if let Some(content) = load_include(r, "doneprintHandle.js") {
                scripts.push(content);
            } else {
                includes_ok = false;
            }
        }
    }

    (scripts, includes_ok)
}

/// Early errors of the test as the script it is, before it is wrapped in the
/// runner's entry function (where e.g. a top-level `return` would be legal).
fn script_early_error(body: &str) -> Option<String> {
    if body.contains("function main(") {
        return None;
    }
    let script = crate::frontend::Parser::new(body).parse().ok()?;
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

/// The scripts of a run in order, as INTERPRETING.md has them: each harness
/// file on its own, then the test, strict only when `strict`.
fn run_scripts(harness: &[String], body: &str, strict: bool) -> Vec<String> {
    let mut scripts = harness.to_vec();
    scripts.push(if strict { format!("\"use strict\";\n{body}") } else { body.to_string() });
    scripts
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

/// Waits for the promises of `Atomics.waitAsync` that are the test's to settle, until it says it is done.
fn settle_waiters(realm: &mut crate::realm::Realm, host: &CaptureHost, cancel: &AtomicBool) -> Result<(), crate::driver::DriverError> {
    const SLICE: Duration = Duration::from_millis(20);
    let done = |host: &CaptureHost| host.lines.borrow().iter().any(|line| line.starts_with("Test262:AsyncTest"));
    while realm.heap_mut().has_async_waiters() && !done(host) && !cancel.load(Ordering::Relaxed) {
        realm.heap_mut().pump_waiters(SLICE);
        realm.perform_microtask_checkpoint(host)?;
    }
    Ok(())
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
    scripts: Vec<String>,
    negative: Option<&crate::test262::metadata::NegativeMeta>,
    test262_mode: bool,
    is_async: bool,
    module: Option<&Path>,
    test_path: &Path,
    can_block: bool,
) -> RunOutcome {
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
                realm.heap_mut().set_can_block(can_block);
            }
            realm.set_interrupt_flag(Some(Arc::clone(&cancel_clone)));
            let result = scripts
                .iter()
                .try_for_each(|script| realm.run_script(&host, script))
                .map_err(Failure::runtime)
                .and_then(|()| match &module {
                    Some(entry) => modules::run_module(&mut realm, &host, &host.imports, entry),
                    None => modules::pump_imports(&mut realm, &host, &host.imports, &test_path),
                })
                .and_then(|()| {
                    if is_async { settle_waiters(&mut realm, &host, &cancel_clone).map_err(Failure::runtime) } else { Ok(()) }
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

    let (harness, includes_ok) = if use_harness {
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

    let can_block = !meta.as_ref().is_some_and(|m| m.flags.iter().any(|f| f == "CanBlockIsFalse"));
    let is_module = meta.as_ref().is_some_and(|m| m.flags.iter().any(|f| f == "module"));
    let absolute = std::fs::canonicalize(&full_path).unwrap_or_else(|_| full_path.clone());
    let raw = has_raw_flag(meta.as_ref());
    let negative = meta.as_ref().and_then(|m| m.negative.as_ref());
    let only_strict = has_only_strict_flag(meta.as_ref());
    let first_scripts = if is_module {
        harness.clone()
    } else if raw {
        vec![source.clone()]
    } else {
        run_scripts(&harness, body, only_strict)
    };
    let early = if is_module || raw {
        None
    } else if only_strict {
        script_early_error(&format!("\"use strict\";\n{body}"))
    } else {
        script_early_error(body)
    };
    let outcome = match early {
        Some(message) => early_outcome(message, negative),
        None => run_one(
            first_scripts,
            negative,
            test262_root.is_some(),
            is_async,
            is_module.then_some(absolute.as_path()),
            &absolute,
            can_block,
        ),
    };

    if matches!(outcome, RunOutcome::Pass) && needs_strict_rerun(meta.as_ref()) {
        let strict_body = format!("\"use strict\";\n{body}");
        let strict_outcome = match script_early_error(&strict_body) {
            Some(message) => early_outcome(message, negative),
            None => run_one(
                run_scripts(&harness, body, true),
                negative,
                test262_root.is_some(),
                is_async,
                None,
                &absolute,
                can_block,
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
    use super::run_scripts;

    #[test]
    fn only_the_test_is_strict() {
        let harness = vec!["a".to_string(), "b".to_string()];
        let sloppy = run_scripts(&harness, "t", false);
        assert_eq!(sloppy, vec!["a", "b", "t"]);
        let strict = run_scripts(&harness, "t", true);
        assert_eq!(strict, vec!["a", "b", "\"use strict\";\nt"]);
    }
}
