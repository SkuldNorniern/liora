//! A realm: one global object and heap that many classic scripts run in,
//! the way a page's `<script>` elements share one window.
//!
//! Each script is compiled on its own and its functions are appended to
//! the realm's function table, so a function made by one script can be
//! called from the next. Top-level declarations become global properties
//! (see [`global_code`]).
use crate::runtime::JsStr;

pub(crate) mod global_code;
pub mod module;
mod module_graph;
mod module_link;
mod program;
#[cfg(test)]
pub(crate) mod probe;

use crate::driver::{Driver, DriverError, uncaught, wrap_classic_script};
use crate::frontend::ast::{Expression, LiteralExpr, LiteralValue, Statement};
use crate::host::{HostHooks, with_host};

use crate::ir::{LowerError, lower_script};
use crate::runtime::{Heap, Value};
use crate::vm::{Completion, Program, interpret_program_with_heap};

pub use global_code::GlobalCode;
pub use module::ModuleSource;
pub use program::ProgramOptions;

pub struct Realm {
    heap: Heap,
    /// Names given to scripts, by the shared text of each script.
    script_names: Vec<(std::rc::Rc<str>, String)>,
    /// The name for the next script run by `run_script_named`.
    pending_script_name: Option<String>,
    instruction_limit: Option<u64>,
    /// Every script's functions; indices stay valid for the realm's life.
    program: Program,
    /// URLs of the modules already linked in this realm.
    modules: crate::fast_hash::HashSet<String>,
    module_infos: crate::fast_hash::HashMap<String, module_link::ModuleInfo>,
    module_requests: crate::fast_hash::HashMap<String, Vec<String>>,
    /// Whether the module helpers (`import()`, `import.meta` support) are installed.
    helpers_installed: bool,
    /// `Intl` is installed before the realm's first script.
    intl_installed: bool,
    /// Running engine-provided code: its functions print as native code.
    native: bool,
    /// Where the code of short scripts is, by name and text: a host runs the same
    /// few lines at every turn.
    compiled: crate::fast_hash::HashMap<(Option<String>, String), CompiledScript>,
    run: program::RunSettings,
}

/// The functions of a script that already ran.
#[derive(Clone, Copy)]
struct CompiledScript {
    entry: usize,
    init_entry: Option<usize>,
}

/// Longest script kept for another run, and how many are.
const KEPT_SCRIPT_LEN: usize = 200;
const KEPT_SCRIPTS: usize = 128;

/// Whether a script can run again as compiled: it declares nothing and makes no functions.
fn runs_again(source: &str) -> bool {
    source.len() <= KEPT_SCRIPT_LEN
        && !["function", "=>", "class", "var ", "let ", "const ", "`", "\\u"].iter().any(|word| source.contains(word))
}

/// ECMA-402 `Intl`, self-hosted.
pub(crate) const INTL: &str = include_str!("intl.js");
/// Runs the self-hosted builtins in the heap of a program that has no realm.
pub(crate) fn install_self_hosted(heap: &mut Heap) {
    for source in [GENERIC, ARRAY_SPEC, TYPED_ARRAY, INTL, ARRAY_ASYNC, DISPOSABLE, SHADOW_REALM] {
        let first = heap.dynamic_chunks.len();
        let mut ctx = crate::runtime::builtins::BuiltinContext { heap, program: None };
        let Ok(run) = crate::runtime::builtins::function_from_text(source, &mut ctx) else { continue };
        let global = ctx.heap.global_object();
        ctx.heap.set_prop(global, "liora_run", run);
        for chunk in &mut ctx.heap.dynamic_chunks[first..] {
            if let Some(source) = std::rc::Rc::make_mut(chunk).source_span.as_mut() {
                source.native = true;
            }
        }
        let _ = crate::runtime::builtins::eval_text("liora_run()", &mut ctx);
        heap.delete_prop(global, "liora_run");
    }
}

/// Spec-exact versions of builtins for unusual receivers.
pub(crate) const GENERIC: &str = include_str!("generic.js");
/// The `Array` methods as the specification has them, self-hosted.
pub(crate) const ARRAY_SPEC: &str = include_str!("array_spec.js");
/// `Array.fromAsync`, self-hosted.
pub(crate) const ARRAY_ASYNC: &str = include_str!("array_async.js");
/// `ShadowRealm`, self-hosted.
pub(crate) const SHADOW_REALM: &str = include_str!("shadow_realm.js");
/// `SuppressedError`, the disposable stacks and what `using` runs, self-hosted.
pub(crate) const DISPOSABLE: &str = include_str!("disposable.js");
/// The typed array, buffer and `DataView` API.
pub(crate) const TYPED_ARRAY: &str = include_str!("typed_array.js");
pub(crate) const WASM_API: &str = include_str!("../wasm/api.js");

impl Default for Realm {
    fn default() -> Self {
        Self::new()
    }
}

impl Realm {
    pub fn new() -> Self {
        let mut heap = Heap::new();
        heap.max_bytes = Some(Self::heap_limit_bytes());
        Self {
            script_names: Vec::new(),
            pending_script_name: None,
            heap,
            instruction_limit: None,
            program: Program {
                chunks: std::rc::Rc::new(crate::vm::ChunkTable::default()),
                entry: 0,
                init_entry: None,
                global_funcs: Vec::new(),
            nested: None,
        },
            modules: crate::fast_hash::HashSet::default(),
            module_infos: crate::fast_hash::HashMap::default(),
            module_requests: crate::fast_hash::HashMap::default(),
            helpers_installed: false,
            intl_installed: false,
            native: false,
            compiled: crate::fast_hash::HashMap::default(),
            run: program::RunSettings::default(),
        }
    }

    /// Budget for each script's bytecode execution, including nested eval.
    /// Parsing and native builtin work are outside this instruction count.
    /// `None` preserves unrestricted execution for standalone embedders.
    /// Approximate bytes scripts may allocate in this realm; see
    /// [`Realm::heap_limit_bytes`].
    pub fn set_heap_limit(&mut self, limit: Option<usize>) {
        self.heap.max_bytes = limit;
    }

    /// Approximate bytes this realm may allocate. Past it one out-of-memory
    /// RangeError is thrown (catchable); 10% further the run is terminated.
    /// Default: `LIORA_HEAP_LIMIT_MB` megabytes, else 2048.
    pub fn heap_limit_bytes() -> usize {
        let mb = std::env::var("LIORA_HEAP_LIMIT_MB").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(2048);
        mb << 20
    }

    /// Keeps `value` alive across script runs (for values the host holds, such
    /// as DOM wrappers). Returns the handle to release it with `unroot`.
    pub fn root(&mut self, value: &Value) -> crate::runtime::heap::gc::RootId {
        self.heap.add_root(value)
    }

    /// Releases a value rooted with `root`; it may be collected once unreachable.
    pub fn unroot(&mut self, id: crate::runtime::heap::gc::RootId) {
        self.heap.remove_root(id);
    }

    /// Whether enough was allocated since the last collection to make one worth its time.
    pub fn wants_collection(&self) -> bool {
        self.heap.wants_collection()
    }

    /// Frees every value scripts can no longer reach. A value only the host holds
    /// is freed too, unless it is rooted or named by `more`: that is asked for further
    /// live values, given those found so far, until it returns none.
    pub fn collect(&mut self, more: crate::runtime::heap::gc::MoreRoots<'_>) -> crate::runtime::heap::gc::GcStats {
        self.heap.collect(more)
    }

    pub fn set_instruction_limit(&mut self, limit: Option<u64>) {
        self.instruction_limit = limit;
    }

    /// Interrupts bytecode execution, including nested eval, when set true.
    /// Parsing, compilation and native builtin work are not preempted.
    ///
    /// A host that installs a flag governs how long scripts run with its own
    /// watchdog, so this also lifts any instruction limit set before it. Set
    /// `set_instruction_limit` after this to keep an explicit limit on top.
    pub fn set_interrupt_flag(&mut self, flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) {
        if flag.is_some() {
            self.instruction_limit = None;
        }
        self.heap.interrupt = flag;
    }

    /// The global object, for hosts that add their own names to it.
    pub fn global(&self) -> Value {
        Value::Object(self.heap.global_object())
    }

    /// Where the last run was stopped by its interrupt flag, if one was: the
    /// innermost position and call depth. Read it after a run fails as cancelled.
    pub fn last_interrupt(&self) -> Option<crate::vm::interpreter::ExecutionPoint> {
        let mut point = self.heap.last_interrupt.clone()?;
        point.line = point.line.saturating_sub(crate::driver::CLASSIC_SCRIPT_LINES_BEFORE);
        Some(point)
    }

    /// Installs the test262 host hooks (`$262`) and the runaway-value limit,
    /// as the test262 runner needs them.
    pub fn enable_test262(&mut self) {
        self.heap.init_test262_globals();
        self.heap.max_bytes = Some(crate::vm::interpreter::TEST262_MAX_BYTES);
    }

    pub fn set_global(&mut self, name: &str, value: Value) {
        let global = self.heap.global_object();
        self.heap.set_prop(global, name, value);
    }

    /// Host setup and callbacks must use values from this realm's heap only.
    /// Heap values stay alive until the next [`Realm::collect`]; root the ones to keep longer.
    pub fn heap_mut(&mut self) -> &mut Heap {
        &mut self.heap
    }

    /// Approximate bytes this realm's heap has allocated (see `Heap::allocated_bytes`).
    pub fn allocated_bytes(&self) -> usize {
        self.heap.allocated_bytes()
    }

    pub fn get_global(&self, name: &str) -> Value {
        self.heap.get_global(name)
    }

    /// Runs one classic script with `host` handling output. Interpreter
    /// only: page code is untrusted.
    /// Runs a script under a name, such as its URL, so that errors thrown in
    /// it can be attributed with `error_script`.
    pub fn run_script_named<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        name: &str,
        source: &str,
    ) -> Result<(), DriverError> {
        // Intl runs as a script of its own; set up before the name applies.
        self.install_intl(host)?;
        self.pending_script_name = Some(name.to_string());
        let result = self.run_script(host, source);
        self.pending_script_name = None;
        result
    }

    /// Promise rejections since the last call, for the host to report:
    /// `Unhandled` when a promise is rejected with no handler, and `Handled`
    /// when a handler later attaches to one of those.
    pub fn take_rejection_events(&mut self) -> Vec<crate::runtime::RejectionEvent> {
        self.heap.take_rejection_events()
    }

    /// The name of the script whose code last threw, when it was run named.
    pub fn error_script(&self) -> Option<String> {
        let address = self.heap.last_throw_script?;
        self.script_names
            .iter()
            .find(|(text, _)| std::rc::Rc::as_ptr(text) as *const u8 as usize == address)
            .map(|(_, name)| name.clone())
    }

    /// Completes an `import()` the host was asked to load (see
    /// [`HostHooks::import_module`]). `Ok` gives the modules to link, the first
    /// being the requested one; liora evaluates them (top-level await included)
    /// and resolves the import with the namespace. `Err` rejects it.
    pub fn finish_import<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        request: crate::host::ImportRequestId,
        result: Result<Vec<ModuleSource>, String>,
    ) -> Result<(), DriverError> {
        let id = request.0;
        match result {
            Ok(modules) => {
                let Some(entry) = modules.first().map(|m| m.url.clone()) else {
                    return self.settle_import(host, id, None, Some(("TypeError", "module has no source".to_string())));
                };
                let kind = self.request_type(host, id)?;
                match self.link_modules(host, &entry, &kind, &modules) {
                    Ok(()) => self.settle_import(host, id, Some(&entry), None),
                    Err(error) => {
                        let kind = if matches!(error, DriverError::Parse { .. } | DriverError::Diagnostic { .. }) { "SyntaxError" } else { "TypeError" };
                        self.settle_import(host, id, None, Some((kind, error.to_string())))
                    }
                }
            }
            Err(message) => self.settle_import(host, id, None, Some(("TypeError", message))),
        }
    }

    fn request_type<H: HostHooks + 'static>(&mut self, host: &H, id: u32) -> Result<String, DriverError> {
        self.run_script(host, &format!("globalThis.__liora_type_probe = __liora_request_type({id});"))?;
        Ok(match self.get_global("__liora_type_probe") {
            Value::String(text) => text.to_string(),
            _ => String::new(),
        })
    }

    fn settle_import<H: HostHooks + 'static>(&mut self, host: &H, id: u32, url: Option<&str>, failure: Option<(&str, String)>) -> Result<(), DriverError> {
        let url = url.map_or("undefined".to_string(), module::js_string);
        let (kind, message) = failure.map_or(("undefined".to_string(), "undefined".to_string()), |(kind, text)| {
            (module::js_string(kind), module::js_string(&crate::diagnostics::without_colors(&text)))
        });
        self.run_script(host, &format!("__liora_settle({id}, {url}, {kind}, {message});"))
    }

    /// Installs the module helpers (`import()` and its bookkeeping) once per realm.
    fn ensure_helpers<H: HostHooks + 'static>(&mut self, host: &H) -> Result<(), DriverError> {
        if self.helpers_installed {
            return Ok(());
        }
        self.helpers_installed = true;
        let import_request = self.heap.alloc_host_function(crate::host::IMPORT_MODULE_BINDING, "__liora_host_import", 3);
        self.set_global("__liora_host_import", import_request);
        let pending = self.pending_script_name.take();
        let installed = self.run_script_spliced(host, module::HELPERS, |_| Ok(()));
        self.pending_script_name = pending;
        installed
    }

    pub fn run_script<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        source: &str,
    ) -> Result<(), DriverError> {
        if self.heap.interrupt.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(crate::vm::VmError::Cancelled.into());
        }
        self.ensure_helpers(host)?;
        self.install_intl(host)?;
        self.run_script_spliced(host, source, |_| Ok(()))
    }

    /// Like [`Realm::run_script`], for code the embedder provides as part of
    /// the platform (DOM and web API shims): its functions'
    /// `toString` shows `[native code]`, as built-ins do.
    pub fn run_native_script<H: HostHooks + 'static>(&mut self, host: &H, source: &str) -> Result<(), DriverError> {
        let native = std::mem::replace(&mut self.native, true);
        let result = self.run_script(host, source);
        self.native = native;
        result
    }

    fn install_intl<H: HostHooks + 'static>(&mut self, host: &H) -> Result<(), DriverError> {
        if self.intl_installed {
            return Ok(());
        }
        self.intl_installed = true;
        // Its own budget: it must not eat into a page script's.
        let limit = self.instruction_limit.take();
        let native = std::mem::replace(&mut self.native, true);
        let result = self
            .run_script_spliced(host, GENERIC, |_| Ok(()))
            .and_then(|()| self.run_script_spliced(host, ARRAY_SPEC, |_| Ok(())))
            .and_then(|()| self.run_script_spliced(host, TYPED_ARRAY, |_| Ok(())))
            .and_then(|()| self.run_script_spliced(host, INTL, |_| Ok(())))
            .and_then(|()| self.run_script_spliced(host, ARRAY_ASYNC, |_| Ok(())))
            .and_then(|()| self.run_script_spliced(host, DISPOSABLE, |_| Ok(())))
            .and_then(|()| self.run_script_spliced(host, SHADOW_REALM, |_| Ok(())))
            .and_then(|()| self.run_script_spliced(host, WASM_API, |_| Ok(())));
        self.native = native;
        self.instruction_limit = limit;
        result
    }

    /// Runs the promise jobs queued so far, and any they queue, to empty. A host
    /// calls this after it completes work that resolves promises outside a script.
    pub fn perform_microtask_checkpoint<H: HostHooks + 'static>(&mut self, host: &H) -> Result<(), DriverError> {
        if self.heap.has_jobs() {
            self.run_script(host, "")?;
        }
        Ok(())
    }

    /// The stack of the last exception thrown in this realm, as V8 prints it:
    /// the message, then one `at` line per frame (innermost first, at most 30).
    pub fn last_exception_stack(&self) -> Option<String> {
        self.heap.last_throw_stack.clone()
    }

    /// The specifiers the module `source` imports statically, so the embedder can fetch them
    /// before [`Realm::run_modules`]. What `import()` names is asked for when it runs.
    pub fn module_requests(source: &str) -> Result<Vec<String>, DriverError> {
        let mut parser = crate::frontend::Parser::new_module(source);
        let parsed = parser
            .parse_module()
            .map_err(|error| DriverError::Parse { error, source: Some(source.to_string()) })?;
        Ok(module::requests(&parsed))
    }

    /// The `type` import attribute of each specifier `source` imports statically (empty for none).
    pub fn module_request_types(source: &str) -> Result<crate::fast_hash::HashMap<String, String>, DriverError> {
        let parsed = crate::frontend::Parser::new_module(source)
            .parse_module()
            .map_err(|error| DriverError::Parse { error, source: Some(source.to_string()) })?;
        module::request_kinds(&parsed).map_err(link_error)
    }

    /// The identity a module of `url` imported with the `type` attribute `kind` is linked under.
    pub fn module_identity(url: &str, kind: &str) -> String {
        module_graph::identity(url, kind)
    }

    /// The URLs of the modules linked in this realm.
    pub fn linked_modules(&self) -> &crate::fast_hash::HashSet<String> {
        &self.modules
    }

    /// Whether the module at `url` has been linked in this realm already.
    pub fn has_module(&self, url: &str) -> bool {
        self.modules.contains(url)
    }

    /// Links and evaluates the module graph rooted at `entry`. `modules`
    /// holds every module of the graph not yet in this realm, with each
    /// specifier's resolved URL. Dependencies run first, each module once.
    pub fn run_modules<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        entry: &str,
        modules: &[ModuleSource],
    ) -> Result<(), DriverError> {
        self.link_modules(host, entry, "", modules)?;
        self.run_script(host, &format!("__liora_evaluate({});", module::js_string(entry)))?;
        self.perform_microtask_checkpoint(host)?;
        self.check_module(host, entry)
    }

    /// Fails with the error the module at `entry` evaluated with, if its evaluation has been
    /// rejected by now. For a host that runs turns of its own after [`Realm::run_modules`].
    pub fn check_module<H: HostHooks + 'static>(&mut self, host: &H, entry: &str) -> Result<(), DriverError> {
        self.run_script_spliced_at(host, &format!("__liora_failure({});", module::js_string(entry)), 0, |_| Ok(()))
    }

    fn run_script_spliced<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        source: &str,
        splice: impl FnOnce(&mut Vec<Statement>) -> Result<(), DriverError>,
    ) -> Result<(), DriverError> {
        self.run_script_spliced_at(host, source, crate::driver::CLASSIC_SCRIPT_LINES_BEFORE, splice)
    }

    /// Runs a spliced script; `line_offset` is the lines the wrapper adds before
    /// the script text (0 when the functions carry their own module text).
    fn run_script_spliced_at<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        source: &str,
        line_offset: u32,
        splice: impl FnOnce(&mut Vec<Statement>) -> Result<(), DriverError>,
    ) -> Result<(), DriverError> {
        self.heap.note_source(source);
        let kept = runs_again(source).then(|| (self.pending_script_name.clone(), source.to_string()));
        if let Some(script) = kept.as_ref().and_then(|key| self.compiled.get(key)).copied() {
            self.pending_script_name = None;
            self.program.entry = script.entry;
            self.program.init_entry = script.init_entry;
            return self.run_entry(host, source, line_offset);
        }
        let wrapped = wrap_classic_script(source);
        // Functions inside `main` and the wrapper within it.
        let mut script = Driver::ast_later(&wrapped, 2)?;
        if let Some(body) = script_body(&mut script.body) {
            splice(body)?;
        }
        // A script that starts with "use strict" is strict throughout, but its
        // directive is spliced away with the wrapper: restate it for the whole.
        if script_body(&mut script.body).is_some_and(|body| body.iter().take_while(|s| matches!(s, Statement::Expression(e) if matches!(e.expression.as_ref(), Expression::Literal(LiteralExpr { value: LiteralValue::String(_), .. })))).any(is_use_strict_directive)) {
            let directive = Driver::ast("\"use strict\";")?;
            script.body.splice(0..0, directive.body);
        }
        let declared = script_body(&mut script.body)
            .map(|body| GlobalCode::rewrite(body, true).declared)
            .unwrap_or_default();
        let functions = lower_script(&script)?;
        // The tree of a large script is larger than its code: free it before running.
        drop(script);
        if functions.iter().any(|function| function.has_indexed_calls()) {
            return Err(DriverError::Lower(LowerError::Unsupported(
                "direct function calls in a realm script".to_string(),
                None,
            )));
        }
        let position = |name: &str| {
            functions
                .iter()
                .position(|f| f.name.as_deref() == Some(name))
        };
        let Some(main) = position("main") else {
            return Ok(());
        };
        let init = position("__init__");

        let base = self.program.chunks.len();
        // The parser made a shared copy already, which its functions hold.
        let text = functions.iter().find_map(|function| function.source_text.as_ref().filter(|text| ***text == *wrapped)).cloned();
        let text: std::rc::Rc<str> = text.unwrap_or_else(|| std::rc::Rc::from(&wrapped[..]));
        drop(wrapped);
        if let Some(name) = self.pending_script_name.take() {
            let key = std::rc::Rc::as_ptr(&text) as *const u8 as usize;
            self.heap.script_names_by_text.insert(key, (name.clone(), line_offset));
            self.script_names.push((std::rc::Rc::clone(&text), name.clone()));
            // Functions keep the text they were parsed from: frames in them name the same script.
            for function in &functions {
                if let Some(source) = function.source_text.as_ref() {
                    let key = std::rc::Rc::as_ptr(source) as *const u8 as usize;
                    // They share a few texts between them.
                    if let std::collections::hash_map::Entry::Vacant(entry) = self.heap.script_names_by_text.entry(key) {
                        entry.insert((name.clone(), line_offset));
                        self.script_names.push((std::rc::Rc::clone(source), name.clone()));
                    }
                }
            }
        }
        for function in functions {
            std::rc::Rc::make_mut(&mut self.program.chunks).push_pending(crate::vm::PendingChunk {
                hir: function,
                base,
                text: Some(std::rc::Rc::clone(&text)),
                native: self.native,
            });
        }
        self.program.entry = base + main;
        self.program.init_entry = init.map(|i| base + i);
        if let Some(key) = kept.filter(|_| self.compiled.len() < KEPT_SCRIPTS) {
            self.compiled.insert(key, CompiledScript { entry: self.program.entry, init_entry: self.program.init_entry });
        }

        if let Err(error) = self.heap.declare_script(&declared, false) {
            let (kind, message) = match error {
                crate::runtime::heap::global_lex::DeclareError::Syntax(message) => ("SyntaxError", message),
                crate::runtime::heap::global_lex::DeclareError::Type(message) => ("TypeError", message),
            };
            return Err(link_error(format!("{kind}: {message}")));
        }

        self.run_entry(host, source, line_offset)
    }

    /// Runs the program from its entry; `source` is the script's text.
    fn run_entry<H: HostHooks + 'static>(&mut self, host: &H, source: &str, line_offset: u32) -> Result<(), DriverError> {
        self.heap.remaining_steps = self.instruction_limit;
        let (program, heap) = (&self.program, &mut self.heap);
        let settings = &mut self.run;
        let result = with_host(host, || {
            interpret_program_with_heap(program, heap, settings.trace, None, settings.jit, settings.detect_loops, settings.stats.as_mut())
        });
        let outcome = match result? {
            Completion::Throw(value) => Err(uncaught(&self.heap, &value, &wrap_classic_script(source), line_offset)),
            Completion::Return(_) | Completion::Normal(_) => Ok(()),
        };
        #[cfg(test)]
        if std::env::var_os("LIORA_GC_STRESS").is_some() {
            self.collect(&mut |_| Vec::new());
        }
        outcome
    }
}

/// A `"use strict"` directive statement.
pub(crate) fn is_use_strict_directive(statement: &Statement) -> bool {
    matches!(
        statement,
        Statement::Expression(expression)
            if matches!(
                expression.expression.as_ref(),
                Expression::Literal(LiteralExpr { value: LiteralValue::String(text), .. })
                    if text == "use strict"
            )
    )
}

/// The statements of the wrapped script itself: the body of
/// `__liora_script__` inside `main`.
fn script_body(body: &mut [Statement]) -> Option<&mut Vec<Statement>> {
    let main = body.iter_mut().find_map(|statement| match statement {
        Statement::FunctionDecl(f) if f.name == "main" => Some(f),
        _ => None,
    })?;
    let Statement::Block(main_body) = std::rc::Rc::make_mut(&mut main.body) else {
        return None;
    };
    let inner = main_body
        .body
        .iter_mut()
        .find_map(|statement| match statement {
            Statement::FunctionDecl(f) if f.name == "__liora_script__" => Some(f),
            _ => None,
        })?;
    match std::rc::Rc::make_mut(&mut inner.body) {
        Statement::Block(block) => Some(&mut block.body),
        _ => None,
    }
}

pub(super) fn link_error(message: String) -> DriverError {
    DriverError::Parse {
        error: crate::frontend::ParseError { code: crate::diagnostics::ErrorCode::ParseUnexpectedToken, message, span: None },
        source: None,
    }
}

pub(super) fn module_error(message: impl Into<String>) -> DriverError {
    DriverError::Lower(LowerError::Unsupported(message.into(), None))
}

/// Early errors of a module's statements, checked as strict code.
pub(super) fn check_module_early_errors(parsed: &mut crate::frontend::ast::Module, source: &str) -> Result<(), DriverError> {
    use crate::frontend::ast::{ExportDecl, ModuleItem};
    let mut script = crate::frontend::Parser::new("'use strict';").parse().map_err(|error| DriverError::Parse { error, source: None })?;
    // The statements move there and back: a copy of a large module's tree is large.
    let empty = || Statement::Empty(crate::frontend::ast::EmptyStmt { id: crate::frontend::ast::NodeId(0), span: parsed.span });
    let mut places: Vec<&mut Statement> = parsed
        .items
        .iter_mut()
        .filter_map(|item| match item {
            ModuleItem::Statement(statement)
            | ModuleItem::Export(ExportDecl::Declaration(statement))
            | ModuleItem::Export(ExportDecl::DefaultDeclaration(statement)) => Some(statement),
            _ => None,
        })
        .collect();
    let first = script.body.len();
    script.body.extend(places.iter_mut().map(|place| std::mem::replace(*place, empty())));
    let checked = crate::frontend::check_early_errors(&script);
    for (place, statement) in places.into_iter().zip(script.body.drain(first..)) {
        *place = statement;
    }
    checked.map_err(|early| DriverError::Diagnostic {
        diagnostics: early.into_iter().map(|e| e.to_diagnostic()).collect(),
        source: Some(source.to_string()),
    })
}

/// What a script prints.
#[cfg(test)]
pub(crate) fn printed_by(script: &str) -> Vec<String> {
    tests::run(&[script])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Capture(Rc<RefCell<Vec<String>>>);

    impl HostHooks for Capture {
        fn print(&self, args: &[&str]) {
            self.0.borrow_mut().push(args.join(" "));
        }
    }

    pub(super) fn run(scripts: &[&str]) -> Vec<String> {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        for script in scripts {
            realm.run_script(&host, script).expect("script runs");
        }
        lines.take()
    }

    #[test]
    fn hot_operators_give_what_cold_ones_do() {
        assert_eq!(run(&[include_str!("../vm/native/operators.js")]), ["checked 275400 bad 0"]);
    }

    #[test]
    fn hot_calls_give_what_cold_ones_do() {
        let expected = include_str!("../vm/native/calls.txt").replace('\r', "");
        assert_eq!(run(&[include_str!("../vm/native/calls.js")]).join("\n"), expected.trim_end());
    }

    #[test]
    fn generators_bind_parameters_when_called_and_inherit_from_their_function() {
        let expected = "a,made,body,3,true|TypeError|sync TypeError|2,3,4|m 5|function 8|TypeError|8,1 anonymous GeneratorFunction function* |\
            [object AsyncFunction] [object GeneratorFunction] true|5 fin|The receiver is not a generator|TypeError|44999850000|2|af 9 AsyncFunction";
        let mut lines = run(&[include_str!("tests/generators.js")]);
        let mut expected: Vec<&str> = expected.split('|').collect();
        // Promises settle in another order here.
        lines.sort();
        expected.sort();
        assert_eq!(lines, expected);
        let source = "function* c() {} const g = c(), h = c(); c.prototype.foo = 7; console.log(g instanceof c, Object.getPrototypeOf(h) === c.prototype, g.foo, 'constructor' in c.prototype);";
        assert_eq!(run(&[source]), ["true true 7 true"]);
    }

    #[test]
    fn array_literals_of_any_length_hold_their_elements_in_order() {
        let long: Vec<String> = (0..40).map(|i| format!("n + {i}")).collect();
        let source = format!(
            "function f(n) {{ return [[], [n], [n, 'a' + n, {{ n }}, [n, [n]]], [{}]]; }}
            let bad = 0; for (let i = 0; i < 1500; i++) {{ const [none, one, four, long] = f(i);
              if (none.length || one[0] !== i || four[1] !== 'a' + i || four[3][1][0] !== i || long.length !== 40 || long[39] !== i + 39 || long[3] !== i + 3) bad++; }}
            const log = []; function* g() {{ log.push([yield 1, (() => {{ log.push('b'); return 2; }})(), yield 3]); }} const it = g(); it.next(); it.next('x'); it.next('z');
            try {{ [log.push('c'), nothing, log.push('d')]; }} catch (e) {{ log.push(e.name); }}
            console.log(bad, JSON.stringify(log), [1, , 2, ...[3, 4], 5].length);",
            long.join(", ")
        );
        assert_eq!(run(&[&source]), [r#"0 ["b",["x",2,"z"],"c","ReferenceError"] 6"#]);
    }

    #[test]
    fn a_class_is_known_by_its_name_and_text() {
        let source = "class A { constructor() {} } class B extends A {} class C { x = 1; constructor(a) {} } const D = class { constructor(a, b) {} }, E = class F { constructor() {} };
            console.log([A, B, C, D, E, class { constructor() {} }].map(c => c.name + c.length).join());
            console.log([A, B, C, D, E].map(c => /^class/.test(String(c)) && String(c).endsWith('}')).join(), String(A), new A().constructor.name);";
        assert_eq!(run(&[source]), ["A0,B0,C1,D2,F0,0", "true,true,true,true,true class A { constructor() {} } A"]);
    }

    #[test]
    fn an_arrow_function_is_shown_to_its_last_paren() {
        assert_eq!(run(&["console.log((() => (1)).toString(), (a => ({ a })).toString() + (async (b) => (b)(1)))"]), ["() => (1) a => ({ a })async (b) => (b)(1)"]);
    }

    #[test]
    fn a_text_that_would_be_too_long_is_a_range_error() {
        let source = "var tried = (name, make) => { try { console.log(name, make().length); } catch (e) { console.log(name, e instanceof RangeError && e.message); } };
            var big = 'x'.repeat(2 ** 16), many = Array(8200).fill(big), sum = add => { let s = add; for (let i = 0; i < 40; i++) s += s; return s; };
            tried('repeat', () => 'ab'.repeat(2 ** 31)); tried('start', () => 'x'.padStart(2 ** 31)); tried('end', () => 'x'.padEnd(2 ** 40, 'ab'));
            tried('add', () => sum('x')); tried('add wide', () => sum('\u{d55c}')); tried('add object', () => { let s = 'x'; for (let i = 0; i < 40; i++) s += { toString: () => s }; return s + ''.concat(); });
            tried('join', () => many.join()); tried('nested', () => [many, many].toString()); tried('json', () => JSON.stringify({ many })); tried('concat', () => ''.concat(...many));
            tried('replace', () => 'x'.repeat(8200).replaceAll('x', big)); tried('fine', () => many.slice(0, 3).join());";
        let refused = |name: &str| format!("{name} Invalid string length");
        let mut expected: Vec<String> = ["repeat", "start", "end", "add", "add wide", "add object", "join", "nested", "json", "concat", "replace"].map(refused).to_vec();
        expected.push("fine 196610".to_string());
        assert_eq!(run(&[source]), expected);
        // What a callback returns is put together after it.
        let source = "var big = 'x'.repeat(2 ** 16); try { 'x'.repeat(8200).replace(/x/g, () => big); } catch (e) { console.log(e.message); }";
        assert_eq!(run(&[source]), ["Invalid string length"]);
    }

    #[test]
    fn assignments_evaluate_their_target_once() {
        let source = "var n = 0, i = 0; const a = [1, 2, 3], of = value => { n++; return value; };
            a[i++] += 5; a[i++] ||= 9; a[i++] ??= 9; console.log(i, a.join());
            of(a)[of(0)] -= 1; of(a)[1]++; --of(a)[2]; console.log(n, a.join()); n = 0;
            const o = { v: 2, get deep() { n++; return this; } }; o.deep.v *= 4; o.deep.v &&= o.deep.v + 1; o.deep.none ??= 'x'; console.log(n, o.v, o.none);
            o.v += o.v += 1; a[0] += a[0] += a[0] = 1; console.log(o.v, a[0]);
            class P { #p = 1; more() { this.#p += 2; this.#p ||= 5; return this.#p++ + this.#p; } } console.log(new P().more());
            class S extends P { more() { return super.more?.() + 1; } } console.log(new S().more());
            made = 0; made ||= 7; made += 1; console.log(made);";
        assert_eq!(run(&[source]), ["3 6,2,3", "4 5,3,2", "4 9 x", "19 11", "7", "8", "8"]);
    }

    #[test]
    fn optional_calls_evaluate_their_callee_once() {
        let source = "var n = 0; const f = () => { n++; return function (...all) { return [this === undefined || this === globalThis, ...all].join(); }; };
            console.log(f()?.(1, 2), n); console.log(f()?.(...[3], 4), n);
            const o = { get m() { n++; return function (x) { return this === o && x; }; }, none: null }; console.log(o.m?.(5), o['m']?.(...[6]), o?.m?.(7), n);
            const no = undefined; console.log(no?.(n++).x.y, o.none?.(n++).z(), o.none?.(n++)[n++], n);
            let deep = () => deep; console.log((deep PART) === deep);"
            .replace("PART", &"?.()".repeat(9));
        assert_eq!(run(&[&source]), ["true,1,2 1", "true,3,4 2", "5 6 7 5", "undefined undefined undefined 5", "true"]);
    }

    #[test]
    fn values_nested_too_deeply_are_errors() {
        let source = "var tried = make => { try { return make() === undefined ? 'nothing' : 'fine'; } catch (e) { return e.name; } };
            var nest = n => { let a = []; for (let i = 0; i < n; i++) a = [a]; return a; }, deep = nest(5000), round = []; round.push(round, round);
            var object = {}; for (let i = 0; i < 5000; i++) object = { object };
            console.log([() => JSON.stringify(deep), () => JSON.stringify(object), () => JSON.parse('['.repeat(5000) + ']'.repeat(5000)), () => deep.join(), () => '' + deep, () => +deep,
                () => deep.flat(Infinity), () => round.flat(Infinity), () => new RegExp('('.repeat(5000) + ')'.repeat(5000)), () => eval('['.repeat(5000) + ']'.repeat(5000))].map(tried).join());
            var some = nest(300); console.log(JSON.stringify(JSON.parse(JSON.stringify(some))) === JSON.stringify(some), some.flat(Infinity).length, some.join() === '');
            console.log(['t\u{d55c}', 'nu\u{d55c}', 'fals\u{d55c}'].map(text => tried(() => JSON.parse(text))).join());";
        let lines = run(&[source]);
        assert!(lines[0].split(',').all(|name| name.ends_with("Error") || name == "fine"), "{lines:?}");
        assert_eq!(lines[1..], ["true 0 true", "SyntaxError,SyntaxError,SyntaxError"]);
    }

    #[test]
    fn functions_know_the_names_they_were_given() {
        let source = "const own = f => [f.name, Object.getOwnPropertyNames(f).includes('name'), JSON.stringify(Object.getOwnPropertyDescriptor(f, 'name'))].join();
            const a = () => 1, b = function () {}, c = class {}, d = class extends c {}, o = { m() {}, k: () => 2, get g() { return 1 } };
            class S { static name = 'mine' } class T { static name() { return 'called' } }
            const n = function inner() { return typeof inner }; function decl() {}
            const g = () => 1; const deleted = delete g.name; const w = () => 1; w.name = 'no'; Object.defineProperty(w, 'name', { value: 'yes' });
            console.log([a, b, c, d, o.m, o.k, n, decl, (() => 1), (function () {}), (class extends c {})].map(own).join(' '));
            console.log(S.name, T.name(), n(), deleted, g.name, w.name, new d() instanceof c, a.length, a.toString());";
        let given = |name: &str| format!("{name},true,{{\"value\":\"{name}\",\"writable\":false,\"enumerable\":false,\"configurable\":true}}");
        let names = ["a", "b", "c", "d", "m", "k", "inner", "decl", "", "", ""].map(given).join(" ");
        assert_eq!(run(&[source]), [names, "mine called function true  yes true 0 () => 1".to_string()]);
    }

    #[test]
    fn array_literals_keep_order_holes_and_shared_variables() {
        let source = "function build(i) { let x = i; const f = () => x++; const row = [x, f(), x, [f, 's' + i], ...'ab', , x]; return row.length + row.slice(0, 3).join() + (6 in row) + row[7] + row[3][1] + row[3][0]() + x; }
            let out = new Set; for (let i = 0; i < 1000; i++) out.add(build(i) === 8 + [i, i, i + 1].join() + false + (i + 1) + 's' + i + (i + 1) + (i + 2));
            console.log([...out].join(), build(1), [,].length, [1, ,].length, [, 2][1]);";
        assert_eq!(run(&[source]), ["true 81,1,2false2s123 1 2 2"]);
    }

    #[test]
    fn a_global_functions_arrows_share_its_this_and_arguments() {
        let source = "function F(a) { this.x = a; var g = () => this.x + arguments.length; return { g }; }
            function plain(a) { return a + 1; }
            class A { constructor() { this.n = 1; } } class B extends A {} class C {}
            console.log(new F(4).g(), plain(1), new B().n, new C() instanceof C, F.toString().length, plain.toString());";
        assert_eq!(run(&[source]), ["5 2 1 true 84 function plain(a) { return a + 1; }"]);
    }

    #[test]
    fn own_methods_named_like_builtins_get_the_arguments_as_written() {
        let source = r#"
            var names = ['trim', 'toLowerCase', 'split', 'slice', 'indexOf', 'includes', 'join', 'shift', 'reverse', 'fill',
                'charAt', 'repeat', 'hasOwnProperty', 'getTime', 'toString', 'get', 'has', 'add', 'set', 'concat', 'unshift'];
            var own = {}, out = [];
            names.forEach(function (n) { own[n] = function () { return n + arguments.length + [].join.call(arguments, '/'); }; });
            out.push(own.trim('a'), own.toLowerCase(1, 2), own.split(','), own.slice(), own.slice(1, 2, 3), own.indexOf(1), own.includes(1),
                own.join(), own.shift(9), own.reverse(8), own.fill(1), own.charAt(), own.repeat(), own.hasOwnProperty(), own.getTime(5),
                own.toString(16), own.get(), own.has(1, 2), own.add(), own.set(1), own.concat(), own.unshift(1, 2));
            var plain = ['a,b'.split(',').length, 'abc'.slice(1), 'abc'.indexOf('c'), [1, 2].join(), [3, 1].slice().length, 'x'.repeat(2), 'q'.charAt(), [0, 0].fill(7).join('')];
            console.log(out.join(' ') + '|' + plain.join(' ') + '|' + [`\uFEFF\xA0a\u3000`.trim(), `\u0085`.trim().length, Number('\uFEFF5'), ' \uFEFFb '.trimStart(), 'c\uFEFF '.trimEnd()].join('.'));
        "#;
        assert_eq!(
            run(&[source]),
            ["trim1a toLowerCase21/2 split1, slice0 slice31/2/3 indexOf11 includes11 join0 shift19 reverse18 fill11 charAt0 repeat0 hasOwnProperty0 \
             getTime15 toString116 get0 has21/2 add0 set11 concat0 unshift21/2|2 bc 2 1,2 2 xx q 77|a.1.5.b .c"]
        );
    }

    #[test]
    fn promise_combinators_reject_when_the_iterator_result_throws() {
        let lines = run(&[
            "var err = new Error('boom'); var poisoned = { done: false };
             Object.defineProperty(poisoned, 'value', { get: function () { throw err; } });
             var it = {}; it[Symbol.iterator] = function () { return { next: function () { return poisoned; } }; };
             Promise.all(it).catch(function (r) { print('all ' + (r === err)); });
             Promise.any(it).catch(function (r) { print('any ' + (r === err)); });
             Promise.race(it).catch(function (r) { print('race ' + (r === err)); });
             Promise.allSettled(it).catch(function (r) { print('settled ' + (r === err)); });
             try { Iterator.from({ next: function () { return poisoned; } }).toArray(); } catch (e) { print('toArray ' + (e === err)); }",
        ]);
        assert_eq!(lines, vec!["toArray true", "all true", "any true", "race true", "settled true"]);
    }

    #[test]
    fn boolean_constructor_inherits_from_function_prototype() {
        let lines = run(&["print(typeof Boolean.bind + ' ' + Function.prototype.isPrototypeOf(Boolean));"]);
        assert_eq!(lines, vec!["function true"]);
    }

    #[test]
    fn bound_function_respects_non_writable_own_properties() {
        let lines = run(&["function f() {}
             var b = f.bind(null);
             Object.defineProperty(b, 'x', { value: 1, writable: false });
             b.x = 2;
             var strict = (function () { 'use strict'; try { b.x = 3; return 'no'; } catch (e) { return e.name; } })();
             print(b.x + ' ' + strict);"]);
        assert_eq!(lines, vec!["1 TypeError"]);
    }

    #[test]
    fn function_length_can_be_redefined_more_than_once() {
        let lines = run(&["function foo() {}
             Object.defineProperty(foo, 'length', { value: undefined });
             Object.defineProperty(foo, 'length', { value: null });
             print(String(foo.length) + ' ' + foo.bind(null, 1).length);"]);
        assert_eq!(lines, vec!["null 0"]);
    }

    #[test]
    fn reflect_construct_takes_a_bound_function_as_target() {
        let lines = run(&["function T(a, b) { this.sum = a + b; this.nt = new.target === T; }
             var B = T.bind(null, 1);
             var r = Reflect.construct(B, [2]);
             print(r.sum + ' ' + r.nt);"]);
        assert_eq!(lines, vec!["3 true"]);
    }

    #[test]
    fn bind_runs_a_throwing_name_getter_of_the_target() {
        let lines = run(&["function t() {}
             Object.defineProperty(t, 'name', { get: function () { throw new Error('g'); } });
             try { t.bind(null); print('no'); } catch (e) { print(e.message); }"]);
        assert_eq!(lines, vec!["g"]);
    }

    #[test]
    fn array_destructuring_uses_an_own_iterator_override() {
        let lines = run(&["var arr = [1, 2];
             arr[Symbol.iterator] = function () { var i = 0; return { next: function () { i++; return { done: i > 1, value: 'x' + i }; } }; };
             var [a, b] = arr;
             print(a + ' ' + b);"]);
        assert_eq!(lines, vec!["x1 undefined"]);
    }

    #[test]
    fn generator_and_async_functions_are_not_constructors() {
        let lines = run(&["function* g() {} async function a() {}
             var out = [];
             [g, a].forEach(function (f) { try { new f(); out.push('no'); } catch (e) { out.push(e.name); } });
             print(out.join(' '));"]);
        assert_eq!(lines, vec!["TypeError TypeError"]);
    }

    #[test]
    fn allocated_bytes_grow_with_the_scripts_a_realm_runs() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        let before = realm.allocated_bytes();
        realm.run_script(&host, "var big = []; for (var i = 0; i < 1000; i++) big.push({ i: i });").expect("script runs");
        assert!(realm.allocated_bytes() > before + 1000 * 64, "{before} -> {}", realm.allocated_bytes());
    }

    #[test]
    fn closures_and_generators_survive_later_scripts_in_the_realm() {
        let out = run(&[
            "var keep = (function() { var x = 5; return function() { return x + 1; }; })(); var n = 0; function* gen() { yield 1; yield 2; } var it = gen(); console.log(it.next().value); function sum(a) { return [1, 2, 3].map(function (v) { return v + a; }); } console.log(sum(1).join());",
            "console.log(keep()); console.log(it.next().value, it.next().done); console.log(sum(10).join()); console.log([4, 5].map(function (v) { return v * 2; }).join());",
            "console.log(keep() + it.next().done + sum(0).length);",
        ]);
        assert_eq!(out, ["1", "2,3,4", "6", "2 true", "11,12,13", "8,10", "10"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
    }

    #[test]
    fn native_functions_preserve_receivers_arguments_and_exceptions() {
        struct Native;
        impl HostHooks for Native {
            fn print(&self, _: &[&str]) {}
            fn call(&self, binding: u32, this: &Value, args: &[Value], heap: &mut Heap) -> Result<Value, Value> {
                assert_eq!(binding, 42);
                let Value::Object(id) = this else { return Err(Value::String("TypeError: receiver required".into())); };
                if heap.get_prop(*id, "brand") != Value::Int(7) {
                    return Err(Value::String("TypeError: wrong receiver".into()));
                }
                let result = heap.alloc_object();
                heap.set_prop(result, "sum", Value::Int(args.iter().map(|v| v.to_i32()).sum()));
                Ok(Value::Object(result))
            }
        }
        let mut realm = Realm::new();
        let function = realm.heap_mut().alloc_host_function(42, "native", 2);
        realm.set_global("native", function.clone());
        let object = realm.heap_mut().alloc_object();
        realm.heap_mut().set_prop(object, "brand", Value::Int(7));
        realm.heap_mut().set_prop(object, "method", function);
        realm.set_global("receiver", Value::Object(object));
        realm.run_script(&Native, r#"
            var direct = receiver.method(20, 22).sum;
            var called = native.call(receiver, 10, 32).sum;
            var applied = native.apply(receiver, [12, 30]).sum;
            var bound = native.bind(receiver)(19, 23).sum;
            var prefixed = native.bind(receiver, 21)(21).sum;
            var kind = typeof native;
        "#).unwrap();
        for name in ["direct", "called", "applied", "bound", "prefixed"] {
            assert_eq!(realm.get_global(name), Value::Int(42), "{name}");
        }
        realm.run_script(&Native, "var text = String(native); var plus = native + '';").unwrap();
        assert_eq!(realm.get_global("text"), Value::String("function native() { [native code] }".into()));
        assert_eq!(realm.get_global("plus"), Value::String("function native() { [native code] }".into()));
        for source in [
            "var failure = ''; try { native.call({}, 1); } catch(e) { failure = e.name; }",
            "var failure = ''; try { new native(); } catch(e) { failure = e.name; }",
            "var failure = ''; try { new (native.bind(receiver))(); } catch(e) { failure = e.name; }",
        ] {
            realm.run_script(&Native, source).unwrap();
            assert_eq!(realm.get_global("failure"), Value::String("TypeError".into()), "{source}");
        }
        assert_eq!(realm.get_global("kind"), Value::String("function".into()));
        // The same function and its heap allocations survive script boundaries.
        realm.run_script(&Native, "var later = receiver.method(40, 2).sum;").unwrap();
        assert_eq!(realm.get_global("later"), Value::Int(42));
        assert!(realm.run_script(&Capture(Rc::new(RefCell::new(Vec::new()))), "receiver.method();").is_err());
    }

    #[test]
    fn getters_and_setters_run_for_reads_and_writes() {
        let lines = run(&[r#"
            var store = { hidden: 1 };
            Object.defineProperty(store, 'value', {
                get: function () { return this.hidden * 10; },
                set: function (v) { this.hidden = v; return 'ignored'; },
                configurable: true
            });
            var assigned = (store.value = 4);
            print(store.value, assigned, store.hidden);

            var literal = { _n: 2, get double() { return this._n * 2; }, set double(v) { this._n = v / 2; } };
            literal.double = 10;
            print(literal.double, literal._n);

            class Temperature {
                constructor(c) { this.c = c; }
                get f() { return this.c * 9 / 5 + 32; }
                set f(v) { this.c = (v - 32) * 5 / 9; }
            }
            var t = new Temperature(100);
            t.f = 32;
            print(new Temperature(100).f, t.c);

            var child = Object.create(store);
            print(child.value);

            var thrown = '';
            var poisoned = Object.defineProperty({}, 'p', { get: function () { throw new Error('boom'); } });
            try { poisoned.p; } catch (e) { thrown = e.message; }
            var readOnly = Object.defineProperty({}, 'r', { get: function () { return 'r'; } });
            readOnly.r = 'changed';
            var desc = Object.getOwnPropertyDescriptor(store, 'value');
            print(thrown, readOnly.r, typeof desc.get, typeof desc.set, 'value' in desc);
        "#]);
        assert_eq!(lines, ["40 4 4", "10 5", "212 0", "40", "boom r function function false"]);
    }

    #[test]
    fn class_fields_and_private_members_initialise_per_instance() {
        let lines = run(&[r#"
            class Base { a = 1; }
            class Sub extends Base { b = this.a + 1; #secret = 'p'; constructor() { super(); this.c = this.b + 1; } reveal() { return this.#secret; } }
            var s = new Sub();
            class Counter { #n = 0; inc = () => ++this.#n; get n() { return this.#n; } #twice() { return this.#n * 2; } twice() { return this.#twice(); } }
            var c = new Counter(); c.inc(); c.inc();
            var other = new Counter();
            print(s.a, s.b, s.c, s.reveal(), c.n, c.twice(), other.n, typeof s.secret);
        "#]);
        assert_eq!(lines, ["1 2 3 p 2 4 0 undefined"]);
    }

    #[test]
    fn loop_conditions_with_short_circuit_operators_run_the_body() {
        let lines = run(&[r#"
            var node = { up: { up: { up: null } } }, depth = 0, c = 0, d = 0;
            while (node && node.up !== undefined && depth < 10) { node = node.up; depth++; }
            do { c++; } while (c > 0 && c < 3);
            while (d < 5 || false) { d++; }
            print(depth, c, d);
        "#]);
        assert_eq!(lines, ["3 3 5"]);
    }

    #[test]
    fn arrow_this_in_script_is_the_global_object() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm.run_script(&host, "(()=>{\"use strict\";console.log(typeof this, this === globalThis);})();\n(()=>{(this.probeY = this.probeY || []).push(1); console.log('ok');})();").unwrap();
        assert_eq!(host.0.borrow().as_slice(), ["object true", "ok"]);
    }

    #[test]
    fn strict_directive_applies_to_top_level_functions() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(&host, "\"use strict\";\nfunction fun() { return typeof this; }\nconsole.log(fun.call('x'));")
            .unwrap();
        assert_eq!(host.0.borrow().as_slice(), ["string"]);
    }

    fn cancel_after_delay(flag: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> std::thread::JoinHandle<()> {
        let flag = std::sync::Arc::clone(flag);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        })
    }

    #[test]
    fn interrupt_in_a_script_callback_reports_line_column_and_snippet() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut realm = Realm::new();
        realm.run_script(&host, "").expect("sets up");
        realm.set_interrupt_flag(Some(std::sync::Arc::clone(&flag)));
        let setter = cancel_after_delay(&flag);
        let error = realm
            .run_script(&host, "function cb() {\n  while (true) {}\n}\ncb();")
            .unwrap_err()
            .to_string();
        setter.join().unwrap();
        assert!(error.contains("cancel"), "{error}");
        let point = realm.last_interrupt().expect("an interrupt point");
        assert_eq!(point.line, 2, "{point:?}");
        assert!(point.column >= 1, "{point:?}");
        assert!(point.snippet.contains("true"), "{point:?}");
        assert!(point.function_head.starts_with("function cb()"), "{point:?}");
    }

    #[test]
    fn interrupt_in_an_engine_callback_still_reports_its_position() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut realm = Realm::new();
        realm.run_script(&host, "").expect("sets up");
        realm.set_interrupt_flag(Some(std::sync::Arc::clone(&flag)));
        let setter = cancel_after_delay(&flag);
        let error = realm
            .run_native_script(
                &host,
                "console.log((function probe() {}).toString());\nvar spin = function () {\n  while (true) {}\n};\nspin();",
            )
            .unwrap_err()
            .to_string();
        setter.join().unwrap();
        assert!(error.contains("cancel"), "{error}");
        assert_eq!(host.0.borrow().first().map(String::as_str), Some("function probe() { [native code] }"));
        let point = realm.last_interrupt().expect("an interrupt point");
        assert_eq!(point.line, 3, "{point:?}");
        assert!(point.snippet.contains("true"), "{point:?}");
    }

    #[test]
    fn interrupt_reports_the_position_it_stopped_at() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut realm = Realm::new();
        realm.run_script(&host, "").expect("sets up");
        realm.set_interrupt_flag(Some(std::sync::Arc::clone(&flag)));
        let setter = cancel_after_delay(&flag);
        let error = realm
            .run_script(&host, "function spin() {\n  while (true) {}\n}\nspin();")
            .unwrap_err()
            .to_string();
        setter.join().unwrap();
        assert!(error.contains("cancel"), "{error}");
        let point = realm.last_interrupt().expect("an interrupt point");
        assert_eq!(point.line, 2, "{point:?}");
        assert!(point.function_head.starts_with("function spin()"), "{point:?}");
        assert!(point.depth >= 2, "{point:?}");
    }

    #[test]
    fn errors_name_the_script_whose_code_threw() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script_named(&host, "https://example.test/a.js", "function boom() {\n  throw new TypeError('x');\n}")
            .unwrap();
        realm.run_script_named(&host, "https://example.test/b.js", "boom();").unwrap_err();
        assert_eq!(realm.error_script().as_deref(), Some("https://example.test/a.js"));
    }

    #[test]
    fn webassembly_api_memory_table_global_and_errors() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(
                &host,
                "var ADD = new Uint8Array([0,97,115,109,1,0,0,0,1,7,1,96,2,127,127,1,127,3,2,1,0,7,7,1,3,97,100,100,0,0,10,9,1,7,0,32,0,32,1,106,11]);
                 var LINK = new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,2,9,1,3,101,110,118,1,102,0,0]);
                 var BOOM = new Uint8Array([0,97,115,109,1,0,0,0,1,4,1,96,0,0,3,2,1,0,7,8,1,4,98,111,111,109,0,0,10,5,1,3,0,0,11]);
                 var mem = new WebAssembly.Memory({ initial: 1, maximum: 3 });
                 var old = mem.buffer;
                 var prev = mem.grow(1);
                 console.log('memory', prev, old.byteLength, mem.buffer.byteLength);
                 var t = new WebAssembly.Table({ element: 'anyfunc', initial: 2 });
                 var before = t.length;
                 var got = t.get(0);
                 var grown = t.grow(1);
                 t.set(1, null);
                 console.log('table', before, got, grown, t.length);
                 var g = new WebAssembly.Global({ value: 'i32', mutable: true }, 5);
                 g.value = 7;
                 var ig = new WebAssembly.Global({ value: 'i32' }, 1);
                 var refused = false;
                 try { ig.value = 2; } catch (e) { refused = e instanceof TypeError; }
                 console.log('global', g.value, refused);
                 WebAssembly.instantiate(ADD, {}).then(function (r) {
                   console.log('instantiate', r.instance.exports.add(2, 3), r.module instanceof WebAssembly.Module);
                 });
                 var resp = { arrayBuffer: function () { return Promise.resolve(ADD.buffer); } };
                 WebAssembly.instantiateStreaming(resp, {}).then(function (r) {
                   console.log('streaming', r.instance.exports.add(4, 5));
                 });
                 console.log('classes', new WebAssembly.CompileError('x') instanceof Error, new WebAssembly.LinkError('x').name, new WebAssembly.RuntimeError('x').name);
                 try { new WebAssembly.Module(new Uint8Array([0, 1, 2, 3])); } catch (e) { console.log('compile', e instanceof WebAssembly.CompileError); }
                 try { new WebAssembly.Instance(new WebAssembly.Module(LINK), { env: { f: 1 } }); } catch (e) { console.log('link', e instanceof WebAssembly.LinkError); }
                 try { new WebAssembly.Instance(new WebAssembly.Module(BOOM)).exports.boom(); } catch (e) { console.log('runtime', e instanceof WebAssembly.RuntimeError); }",
            )
            .expect("webassembly api");
        assert_eq!(
            host.0.borrow().as_slice(),
            [
                "memory 1 0 131072",
                "table 2 null 2 3",
                "global 7 true",
                "classes true LinkError RuntimeError",
                "compile true",
                "link true",
                "runtime true",
                "instantiate 5 true",
                "streaming 9",
            ]
        );
    }

    /// The bytes of the file named by `LIORA_WASM_FIXTURE` as a global `bytes`
    /// ArrayBuffer; `None` when the variable is unset (the test then passes).
    fn fixture_bytes(realm: &mut Realm) -> Option<()> {
        let path = std::env::var("LIORA_WASM_FIXTURE").ok()?;
        let data = std::fs::read(path).expect("read the wasm fixture");
        let id = realm.heap_mut().alloc_array_buffer(data);
        realm.set_global("bytes", Value::Object(id));
        Some(())
    }

    #[test]
    fn discord_wasm_module_through_the_js_api() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        if fixture_bytes(&mut realm).is_none() {
            return;
        }
        realm
            .run_script(
                &host,
                r#"
                var m = new WebAssembly.Module(new Uint8Array(bytes));
                var imports = WebAssembly.Module.imports(m);
                var exports = WebAssembly.Module.exports(m);
                var kinds = {};
                imports.forEach(function (i) { kinds[i.kind] = (kinds[i.kind] || 0) + 1; });
                console.log('module', WebAssembly.validate(bytes), imports.length, exports.length, JSON.stringify(kinds));
                var stubs = {};
                imports.forEach(function (i) {
                  if (!stubs[i.module]) stubs[i.module] = {};
                  stubs[i.module][i.name] = function () { return 0; };
                });
                var inst = new WebAssembly.Instance(m, stubs);
                var names = Object.keys(inst.exports);
                console.log('instance', names.length, names.slice(0, 12).join(','));
                var results = [];
                names.forEach(function (name) {
                  var f = inst.exports[name];
                  if (typeof f !== 'function') { results.push(name + ':' + (f instanceof WebAssembly.Memory ? 'mem' : typeof f)); return; }
                  try { var r = f(); results.push(name + '=' + (r === undefined ? 'u' : String(r))); }
                  catch (e) { results.push(name + '!' + e.name + ':' + String(e.message).slice(0, 80)); }
                });
                console.log('calls', results.join(' '));
                "#,
            )
            .expect("discord module");
        let lines = host.0.borrow();
        assert!(lines[0].starts_with("module true 114 49"), "{lines:?}");
        assert!(lines[1].starts_with("instance 31 memory"), "{lines:?}");
        assert!(lines[2].starts_with("calls memory:mem"), "{lines:?}");
    }

    #[test]
    fn externref_values_round_trip_through_the_js_api() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(
                &host,
                r#"
                // (func (param externref) (result externref) local.get 0), exported as "id".
                var bytes = new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,111,1,111,3,2,1,0,7,6,1,2,105,100,0,0,10,6,1,4,0,32,0,11]);
                var ex = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports;
                var o = { a: 1 };
                console.log(ex.id(o) === o, ex.id(undefined) === undefined, ex.id(null) === null, ex.id("s"));
                "#,
            )
            .expect("externref round trip");
        assert_eq!(host.0.borrow().as_slice(), ["true true true s"]);
    }

    /// Timing harness for big bundles: runs `LIORA_PERF_FILE` (after the
    /// optional DOM-stub prelude `LIORA_PERF_PRELUDE`) and prints the phases.
    #[test]
    #[ignore]
    fn perf_run_bundle() {
        let Ok(path) = std::env::var("LIORA_PERF_FILE") else { return };
        let source = std::fs::read_to_string(path).expect("read bundle");
        let prelude = std::env::var("LIORA_PERF_PRELUDE")
            .ok()
            .map(|p| std::fs::read_to_string(p).expect("read prelude"))
            .unwrap_or_default();
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        let t = std::time::Instant::now();
        let lex = {
            let s = std::time::Instant::now();
            let n = crate::frontend::Lexer::new(source.clone()).tokenize().len();
            eprintln!("LEX tokens={n}");
            s.elapsed()
        };
        eprintln!("LEX time={:?}", lex);
        let parse = {
            let s = std::time::Instant::now();
            let _ = crate::frontend::Parser::new(&source).parse();
            s.elapsed()
        };
        let (lower_time, compile_time) = {
            let mut parser = crate::frontend::Parser::new(&source);
            match parser.parse() {
                Ok(script) => {
                    let s = std::time::Instant::now();
                    let lowered = crate::ir::lower_script_with_globals(&script);
                    let lower = s.elapsed();
                    let c = std::time::Instant::now();
                    if let Err(e) = &lowered { eprintln!("LOWER-ERR {:?}", e); }
                    if let Ok((funcs, _)) = &lowered { eprintln!("FUNCS {}", funcs.len()); }
                    if let Ok((funcs, _)) = lowered {
                        let _ = crate::ir::compile_functions(&funcs);
                    }
                    (lower, c.elapsed())
                }
                Err(_) => (std::time::Duration::ZERO, std::time::Duration::ZERO),
            }
        };
        eprintln!("PHASE lower={:?} compile={:?}", lower_time, compile_time);
        let prelude_result = realm.run_script(&host, &prelude);
        let t_prelude = t.elapsed();
        let t_run = std::time::Instant::now();
        let result = if std::env::var("LIORA_PERF_MODULE").is_ok() {
            match Realm::module_requests(&source) {
                Ok(reqs) => eprintln!("MODULE requests={}", reqs.len()),
                Err(e) => eprintln!("MODULE-PARSE-ERR {e:?}"),
            }
            let entry = std::env::var("LIORA_PERF_MODULE").unwrap_or_default();
            realm.run_modules(&host, &entry, &[crate::realm::module::ModuleSource { url: entry.clone(), source: source.clone(), resolved: Default::default() }]).map(|_| ()).map_err(|e| e.into())
        } else {
            realm.run_script(&host, &source)
        };
        let run = t_run.elapsed();
        for line in host.0.borrow().iter().take(60) { eprintln!("HOST {}", line.chars().take(400).collect::<String>()); }
        eprintln!(
            "PERF parse={:?} prelude={:?} run_total={:?} result={:?} prelude_ok={}",
            parse,
            t_prelude,
            run,
            result.as_ref().map(|_| "ok".to_string()).unwrap_or_else(|e| format!("{e:?}").chars().take(300).collect()),
            prelude_result.is_ok()
        );
    }

    #[test]
    fn webassembly_api_compiles_and_runs_an_exported_function() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(
                &host,
                "var bytes = new Uint8Array([0,97,115,109,1,0,0,0,1,7,1,96,2,127,127,1,127,3,2,1,0,7,7,1,3,97,100,100,0,0,10,9,1,7,0,32,0,32,1,106,11]);
                 var m = new WebAssembly.Module(bytes);
                 var inst = new WebAssembly.Instance(m, {});
                 console.log(inst.exports.add(2, 3), WebAssembly.validate(bytes), typeof globalThis.liora_wasm);",
            )
            .expect("webassembly api");
        assert_eq!(host.0.borrow().as_slice(), ["5 true undefined"]);
    }

    #[test]
    fn host_interrupt_flag_lifts_the_instruction_limit() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut realm = Realm::new();
        realm.set_instruction_limit(Some(10));
        realm.set_interrupt_flag(Some(flag));
        realm
            .run_script(&host, "var total = 0; for (var i = 0; i < 100000; i++) { total += i; } console.log(total);")
            .expect("no instruction limit under a host watchdog");
        assert_eq!(host.0.borrow().as_slice(), ["4999950000"]);
    }

    #[test]
    fn rejections_report_unhandled_then_handled() {
        use crate::runtime::RejectionEvent;
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(&host, "var p = Promise.reject(new Error('boom')); var q = Promise.resolve(1);")
            .unwrap();
        let events = realm.take_rejection_events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(matches!(events[0], RejectionEvent::Unhandled { .. }), "{events:?}");
        realm.run_script(&host, "p.catch(function (e) { console.log(e.message); });").unwrap();
        let later = realm.take_rejection_events();
        assert!(matches!(later.as_slice(), [RejectionEvent::Handled { .. }]), "{later:?}");
        realm.run_script(&host, "var r = Promise.reject(2); r.catch(function () {});").unwrap();
        let handled_at_once = realm.take_rejection_events();
        assert!(matches!(handled_at_once.as_slice(), [RejectionEvent::Unhandled { .. }, RejectionEvent::Handled { .. }]), "{handled_at_once:?}");
    }

    #[test]
    fn top_level_this_is_the_global_object() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm.run_script(&host, "console.log(typeof this, this === globalThis);\n(this.probeX = this.probeX || []).push(1);").unwrap();
        assert_eq!(host.0.borrow().as_slice(), ["object true"]);
    }

    #[test]
    fn uncaught_position_comes_from_the_defining_script() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(&host, "function boom() {\n  throw undefined;\n}")
            .unwrap();
        let error = realm
            .run_script(&host, "var pad = 1;\nvar more = 2;\nboom();")
            .unwrap_err()
            .to_string();
        assert!(error.contains("(at 2:9, near `undefined;`)"), "{error}");
    }

    #[test]
    fn rethrown_error_keeps_the_position_of_its_own_script() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(&host, "var saved;\ntry { null.x; } catch (e) { saved = e; }")
            .unwrap();
        realm.run_script(&host, "var pad = 1;\nthrow saved;").unwrap_err();
        let error = realm
            .run_script(&host, "var other = 1;\nvar more = 2;\nthrow saved;")
            .unwrap_err()
            .to_string();
        assert!(error.contains("(at 2:"), "{error}");
        assert!(error.contains("near `null.x;"), "{error}");
    }

    #[test]
    fn uncaught_reports_name_the_script_that_threw() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm.run_script(&host, "var first = 1;\nfunction ok() { return 1; }").unwrap();
        let error = realm
            .run_script(&host, "function boom() {\n  throw new TypeError('second');\n}\nboom();")
            .unwrap_err()
            .to_string();
        assert!(error.contains("(at 2:13, near `TypeError('second');`)"), "{error}");
        let thrown = realm.run_script(&host, "var v = 0;\nthrow 42;").unwrap_err().to_string();
        assert!(thrown.contains("(at 2:7, near `42;`)"), "{thrown}");
    }

    #[test]
    fn closures_share_the_variables_they_capture() {
        let lines = run(&[
            r#"
            (function () {
                var list = [1, 2];
                function size() { return list.length; }
                var count = 0;
                function bump() { count++; return count; }
                function read() { return count; }
                globalThis.size = size; globalThis.bump = bump; globalThis.read = read;
                print(size(), bump(), read());
                list = [1, 2, 3];
                count = 10;
            })();
            "#,
            "print(size(), bump(), read(), bump(), read());",
            r#"
            var make = function () { var n = 0; return { inc: function () { n++; }, get: function () { return n; } }; };
            var a = make(), b = make();
            a.inc(); a.inc(); b.inc();
            print(a.get(), b.get());
            "#,
        ]);
        assert_eq!(lines, ["2 1 1", "3 11 11 12 12", "2 1"]);
    }

    #[test]
    fn methods_named_like_builtins_call_the_objects_own_methods() {
        let lines = run(&[r#"
            var bag = { items: [], add: function (v) { this.items.push(v); return 'added'; },
                get: function (k) { return 'got ' + k; }, set: function (k, v) { return k + '=' + v; },
                has: function () { return 'mine'; }, join: function () { return 'joined'; },
                trim: function () { return 'trimmed'; }, toString: function () { return 'bag'; } };
            print(bag.add(1), bag.items.length, bag.get('a'), bag.set('k', 2), bag.has(0), bag.join(), bag.trim(), bag.toString());
            var Proto = function () {}; Proto.prototype.add = function (v) { return v * 2; };
            print(new Proto().add(21));
            var map = new Map(); map.set('x', 1); var set = new Set(); set.add(2);
            print(map.get('x'), set.has(2), [1, 2].join('-'), ' t '.trim(), ({}).hasOwnProperty('x'));
        "#]);
        assert_eq!(lines, ["added 1 got a k=2 mine joined trimmed bag", "42", "1 true 1-2 t false"]);
    }

    #[test]
    fn host_accessors_are_visible_to_reflection() {
        struct Stored(RefCell<String>);
        impl HostHooks for Stored {
            fn print(&self, _: &[&str]) {}
            fn call(&self, binding: u32, this: &Value, args: &[Value], heap: &mut Heap) -> Result<Value, Value> {
                let Value::Object(id) = this else { return Err(Value::String("TypeError: receiver required".into())); };
                let tag = heap.get_prop(*id, "tag").to_string();
                match binding {
                    1 => Ok(Value::String(JsStr::from(format!("{tag}:{}", self.0.borrow())))),
                    2 => {
                        *self.0.borrow_mut() = args.first().map(Value::to_string).unwrap_or_default();
                        Ok(Value::Undefined)
                    }
                    _ => Err(Value::String("TypeError: unknown".into())),
                }
            }
        }
        let host = Stored(RefCell::new("start".into()));
        let mut realm = Realm::new();
        let prototype = realm.heap_mut().alloc_object();
        realm.heap_mut().define_host_accessor(prototype, "text", Some(1), Some(2));
        let element = realm.heap_mut().alloc_object_with_prototype(Some(prototype));
        realm.heap_mut().set_prop(element, "tag", Value::String("p".into()));
        realm.set_global("proto", Value::Object(prototype));
        realm.set_global("element", Value::Object(element));
        realm.run_script(&host, r#"
            var d = Object.getOwnPropertyDescriptor(proto, 'text');
            var isAccessor = typeof d.get === "function" && typeof d.set === "function";
            var inOperator = 'text' in proto;
            var own = proto.hasOwnProperty('text');
            var named = Object.getOwnPropertyNames(proto).indexOf('text') >= 0;
            var viaGetter = d.get.call(element);
            d.set.call(element, 'next');
            var viaProperty = element.text;
        "#).unwrap();
        let global = |name| realm.get_global(name).to_string();
        assert_eq!(global("isAccessor"), "true");
        assert_eq!(global("inOperator"), "true");
        assert_eq!(global("own"), "true");
        assert_eq!(global("named"), "true");
        assert_eq!(global("own"), "true");
        assert_eq!(global("named"), "true");
        assert_eq!(global("viaGetter"), "p:start");
        assert_eq!(global("viaProperty"), "p:next");
    }

    #[test]
    fn script_accessors_take_over_host_accessors() {
        struct Named;
        impl HostHooks for Named {
            fn print(&self, _: &[&str]) {}
            fn call(&self, binding: u32, _: &Value, _: &[Value], _: &mut Heap) -> Result<Value, Value> {
                Ok(Value::String(JsStr::from(if binding == 1 { "host" } else { "set" })))
            }
        }
        let mut realm = Realm::new();
        let prototype = realm.heap_mut().alloc_object();
        for key in ["near", "own", "half", "gone", "data", "read"] {
            realm.heap_mut().define_host_accessor(prototype, key, Some(1), Some(2));
        }
        realm.set_global("proto", Value::Object(prototype));
        realm.run_script(&Named, r#"
            var got = [];
            function Near() {}
            Near.prototype = Object.create(proto, { near: { get: function () { return 'mine'; }, set: function (v) { this.kept = v; }, configurable: true } });
            var near = new Near();
            near.near = 'v';
            got.push(near.near, near.kept, near['ne' + 'ar'], near.own);
            var plain = Object.create(proto);
            Object.defineProperty(plain, 'own', { get: function () { return 'instance'; }, configurable: true });
            got.push(plain.own);
            Object.defineProperty(proto, 'own', { get: function () { return 'replaced'; } });
            got.push(near.own, plain.own);
            Object.defineProperty(proto, 'half', { set: function (v) { this.half2 = v; } });
            near.half = 7;
            got.push(near.half, near.half2);
            got.push(delete proto.gone, near.gone, 'gone' in proto);
            Object.defineProperty(proto, 'data', { value: 5 });
            got.push(near.data);
            got.push(Reflect.get(near, 'read'), new Proxy(near, {}).read);
            var result = got.join();
        "#).unwrap();
        assert_eq!(
            realm.get_global("result").to_string(),
            "mine,v,mine,host,instance,replaced,instance,host,7,true,,false,5,host,host"
        );
    }

    #[test]
    fn host_accessors_read_and_write_through_the_host_on_inheriting_objects() {
        struct Stored(RefCell<String>);
        impl HostHooks for Stored {
            fn print(&self, _: &[&str]) {}
            fn call(&self, binding: u32, this: &Value, args: &[Value], heap: &mut Heap) -> Result<Value, Value> {
                let Value::Object(id) = this else { return Err(Value::String("TypeError: receiver required".into())); };
                let tag = heap.get_prop(*id, "tag").to_string();
                match binding {
                    1 => Ok(Value::String(JsStr::from(format!("{tag}:{}", self.0.borrow())))),
                    2 => {
                        let value = args.first().map(Value::to_string).unwrap_or_default();
                        if value == "bad" {
                            return Err(Value::String("TypeError: rejected".into()));
                        }
                        *self.0.borrow_mut() = value;
                        Ok(Value::Undefined)
                    }
                    _ => Err(Value::String("TypeError: unknown".into())),
                }
            }
        }
        let host = Stored(RefCell::new("start".into()));
        let mut realm = Realm::new();
        let prototype = realm.heap_mut().alloc_object();
        realm.heap_mut().define_host_accessor(prototype, "text", Some(1), Some(2));
        realm.heap_mut().define_host_accessor(prototype, "fixed", Some(1), None);
        let element = realm.heap_mut().alloc_object_with_prototype(Some(prototype));
        realm.heap_mut().set_prop(element, "tag", Value::String("p".into()));
        realm.set_global("element", Value::Object(element));
        realm.run_script(&host, r#"
            var before = element.text;
            element.text = 'changed';
            var after = element.text;
            var dynamic = element['te' + 'xt'];
            element.fixed = 'ignored';
            var fixed = element.fixed;
            var thrown = '';
            try { element.text = 'bad'; } catch (e) { thrown = String(e); }
            var kept = element.text;
        "#).unwrap();
        let global = |name| realm.get_global(name).to_string();
        assert_eq!(global("before"), "p:start");
        assert_eq!(global("after"), "p:changed");
        assert_eq!(global("dynamic"), "p:changed");
        assert_eq!(global("fixed"), "p:changed");
        assert!(global("thrown").contains("rejected"), "{}", global("thrown"));
        assert_eq!(global("kept"), "p:changed");
    }

    #[test]
    fn host_can_interrupt_nested_eval_and_resume_the_realm() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let flag = Arc::new(AtomicBool::new(true));
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm.set_interrupt_flag(Some(flag.clone()));
        assert!(realm.run_script(&host, "var interrupted = 1;").unwrap_err().to_string().contains("execution cancelled"));
        assert_eq!(realm.get_global("interrupted"), Value::Undefined);
        flag.store(false, Ordering::Relaxed);
        realm.set_instruction_limit(Some(20_000_000));
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            flag.store(true, Ordering::Relaxed);
        });
        let result = realm.run_script(&host, "try { eval('while (true) {}'); } catch (e) {} while (true) {}");
        worker.join().unwrap();
        assert!(result.unwrap_err().to_string().contains("execution cancelled"));
        realm.set_interrupt_flag(None);
        realm.run_script(&host, "var answer = 42;").unwrap();
        assert_eq!(realm.get_global("answer").to_i64(), 42);
    }

    #[test]
    fn high_builtin_ids_dispatch_promise_methods() {
        let out = run(&[
            "Promise.all([1, 2]).then(function(a) { console.log(a.length, a[0], a[1]); });",
            "Promise.resolve(7).finally().then(function(v) { console.log(v); });",
        ]);
        assert_eq!(out, ["2 1 2", "7"]);
    }

    #[test]
    fn script_budget_stops_loops_and_recovers_for_the_next_script() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm.set_instruction_limit(Some(2_000));
        for source in [
            "while (true) {}",
            "function spin() { while (true) {} } spin();",
            "try { eval('while (true) {}'); } catch (e) {} while (true) {}",
        ] {
            let error = realm
                .run_script(&host, source)
                .expect_err("budget must stop script");
            assert!(
                error.to_string().contains("instruction limit exceeded"),
                "{error}"
            );
            realm
                .run_script(&host, "var answer = 42;")
                .expect("new script has a fresh budget");
            assert_eq!(realm.get_global("answer").to_i64(), 42);
        }
        realm.set_instruction_limit(Some(0));
        assert!(realm.run_script(&host, "var answer = 99;").is_err());
        assert_eq!(realm.get_global("answer").to_i64(), 42);
        realm.set_instruction_limit(None);
        realm.run_script(&host, "answer = 7;").unwrap();
        assert_eq!(realm.get_global("answer").to_i64(), 7);
    }

    #[test]
    fn labeled_switch_breaks_and_global_case_expressions() {
        let out = run(&[
            "var key = 'object'; var other = 'function'; var n = 0; a: switch(key) { case 'object': n = 1; break a; case other: n = 2; break a; default: n = 3; } console.log(n);",
            "key = 'function'; a: switch(key) { case other: n = 4; break a; default: n = 5; } console.log(n);",
            "key = 'missing'; a: switch(key) { case other: n = 6; break a; default: n = 7; } console.log(n);",
        ]);
        assert_eq!(out, ["1", "4", "7"]);
    }

    #[test]
    fn direct_eval_in_static_field_of_global_class_sees_class_as_this() {
        let out = run(&[
            "class C { static f = 'test'; static g = eval('this.f') + eval('typeof this'); } console.log(C.g);",
        ]);
        assert_eq!(out, ["testfunction"]);
    }

    #[test]
    fn number_constants_include_infinities_and_smallest_subnormal() {
        let out = run(&[
            "console.log(Number.POSITIVE_INFINITY === Infinity, Number.NEGATIVE_INFINITY === -Infinity, Number.isNaN(Number.NaN), Number.MIN_VALUE > 0, Number.MIN_VALUE / 2 === 0, Number.MAX_VALUE > 1);",
        ]);
        assert_eq!(out, ["true true true true true true"]);
    }

    #[test]
    fn empty_strings_are_false_in_branches_and_loops() {
        let out = run(&[
            "var n = 0; for (; ''; ) { n++; break; } if ('') n++; console.log(n, Boolean(''), !'', Boolean('0'));",
        ]);
        assert_eq!(out, ["0 false true true"]);
    }

    #[test]
    fn unary_minus_preserves_signed_zero() {
        let out = run(&[
            "var z = 0; console.log(Object.is(-0, 0), Object.is(-z, -0), 1 / -z === -Infinity, Object.is(-(-0), 0));",
        ]);
        assert_eq!(out, ["false true true true"]);
    }

    #[test]
    fn global_for_update_preserves_expression_control_flow() {
        let out = run(&[
            "var i = 0; var n = 0; for (; i < 3; i++) { n++; } console.log(i, n);",
            "i = 0; n = 0; for (; i < 3; i++) { if (i === 1) continue; n++; } console.log(i, n);",
            "i = 0; a: { for (; i < 3; i++) { if (i === 1) break a; } i = 99; } console.log(i);",
        ]);
        assert_eq!(out, ["3 3", "3 2", "1"]);
    }

    #[test]
    fn labeled_blocks_exit_without_running_the_tail() {
        let out = run(&[
            "function count() { var n = 0; a: { for (var i = 0; i < 3; i++) { n++; if (i === 1) break a; } n = 99; } return n; } console.log(count());",
            "function f() { outer: { inner: { break outer; } return 99; } return 7; } console.log(f());",
            "function g() { a: { return 42; } return 99; } console.log(g());",
            "a: { break a; } a: { console.log(3); break a; console.log(99); }",
        ]);
        assert_eq!(out, ["2", "7", "42", "3"]);
    }

    #[test]
    fn scripts_share_declarations() {
        let out = run(&[
            "var count = 1; function bump() { count = count + 1; return count; }",
            "bump(); console.log(count, bump(), typeof bump);",
        ]);
        assert_eq!(out, ["2 3 function"]);
    }

    #[test]
    fn closures_and_functions_see_one_binding() {
        let out = run(&[
            "var n = 0; var inc = function () { n++; }; function get() { return n; } inc(); inc();",
            "console.log(n, get(), globalThis.n);",
        ]);
        assert_eq!(out, ["2 2 2"]);
    }

    #[test]
    fn functions_from_earlier_scripts_stay_callable() {
        let out = run(&[
            "window = globalThis; window.later = function (x) { return x * 2; };",
            "function helper() { return 1; } console.log(later(21) + helper());",
            "console.log(later(1), helper());",
        ]);
        assert_eq!(out, ["43", "2 1"]);
    }

    #[test]
    fn a_declared_name_starts_undefined() {
        let out = run(&["console.log(typeof x); var x = 1;", "console.log(x);"]);
        assert_eq!(out, ["undefined", "1"]);
    }

    #[test]
    fn an_error_leaves_the_realm_usable() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm.run_script(&host, "var kept = 5;").expect("runs");
        assert!(realm.run_script(&host, "missing();").is_err());
        realm.run_script(&host, "console.log(kept);").expect("runs");
        assert_eq!(lines.take(), ["5"]);
    }

    fn run_graph(entry: &str, modules: &[(&str, &str, &[(&str, &str)])]) -> Vec<String> {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        let sources: Vec<ModuleSource> = modules
            .iter()
            .map(|(url, source, resolved)| ModuleSource {
                url: url.to_string(),
                source: source.to_string(),
                resolved: resolved.iter().map(|(s, u)| (s.to_string(), u.to_string())).collect(),
            })
            .collect();
        realm.run_modules(&host, entry, &sources).expect("modules run");
        lines.take()
    }

    fn graph_error(entry: &str, modules: &[(&str, &str, &[(&str, &str)])]) -> String {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        let sources: Vec<ModuleSource> = modules
            .iter()
            .map(|(url, source, resolved)| ModuleSource {
                url: url.to_string(),
                source: source.to_string(),
                resolved: resolved.iter().map(|(s, u)| (s.to_string(), u.to_string())).collect(),
            })
            .collect();
        realm.run_modules(&host, entry, &sources).expect_err("modules fail").to_string()
    }

    #[test]
    fn a_missing_or_ambiguous_import_fails_before_any_module_runs() {
        let missing = graph_error("m", &[("m", "console.log('ran'); import { nope } from './d';", &[("./d", "d")]), ("d", "export var a = 1;", &[])]);
        assert!(missing.contains("does not provide an export named 'nope'"), "{missing}");
        let ambiguous = graph_error(
            "m",
            &[
                ("m", "console.log('ran'); import { x } from './s';", &[("./s", "s")]),
                ("s", "export * from './a'; export * from './b';", &[("./a", "a"), ("./b", "b")]),
                ("a", "export var x = 1;", &[]),
                ("b", "export var x = 2;", &[]),
            ],
        );
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");
        let duplicate = graph_error("m", &[("m", "export var a; export { a as b }; export function b() {}", &[])]);
        assert!(duplicate.contains("duplicate export"), "{duplicate}");
        let undeclared = graph_error("m", &[("m", "export { nothing };", &[])]);
        assert!(undeclared.contains("not declared"), "{undeclared}");
    }

    #[test]
    fn module_code_rejects_await_outside_async_code_and_new_target_outside_functions() {
        for source in [
            "function f() { await 1; }",
            "async function f() { function g() { await 1; } }",
            "const f = () => { await 1; };",
            "const f = async () => { const g = () => await 1; };",
            "function f() { for await (const x of []) ; }",
            "new.target;",
            "const f = () => new.target;",
        ] {
            let error = graph_error("m", &[("m", source, &[])]);
            assert!(error.contains("LIORA-PARSE") || error.contains("LIORA-EARLY"), "{source}: {error}");
        }
        let lines = run_graph("m", &[("m", "function f() { return new.target; } const g = async () => { await 1; }; await 0; console.log(f(), typeof g);", &[])]);
        assert_eq!(lines, ["undefined function"]);
    }

    #[test]
    fn imported_namespaces_and_bindings_cannot_be_assigned() {
        let lines = run_graph(
            "m",
            &[
                ("m", "import * as ns from './d'; import { v } from './d'; const t = (f) => { try { f(); return 'ok'; } catch (e) { return e.constructor.name; } }; console.log(t(() => { ns = 1; }), t(() => { v = 1; }), t(() => { ns++; }), t(() => { ns.v = 1; }));", &[("./d", "d")]),
                ("d", "export var v = 1;", &[]),
            ],
        );
        assert_eq!(lines, ["TypeError TypeError TypeError TypeError"]);
    }

    #[test]
    fn json_and_text_modules_export_their_content_as_default() {
        let lines = run_graph(
            "m",
            &[
                (
                    "m",
                    "import data from './d.json' with { type: 'json' }; import * as ns from './d.json' with { type: 'json' }; import words from './t.txt' with { type: 'text' };
                     console.log(data.a[1], Object.getOwnPropertyNames(ns).join(), typeof words, words.length);",
                    &[("./d.json", "d.json"), ("./t.txt", "t.txt")],
                ),
                ("d.json", "{ \"a\": [1, 2] }", &[]),
                ("t.txt", "{ \"a\": [1, 2] }", &[]),
            ],
        );
        assert_eq!(lines, ["2 default string 15"]);
        let invalid = graph_error("m", &[("m", "import d from './d.json' with { type: 'json' };", &[("./d.json", "d.json")]), ("d.json", "{ nope", &[])]);
        assert!(invalid.contains("JSON") || invalid.contains("json") || invalid.contains("Unexpected"), "{invalid}");
        let unknown = graph_error("m", &[("m", "import './d.json' with { type: 'bytes' };", &[("./d.json", "d.json")]), ("d.json", "1", &[])]);
        assert!(unknown.contains("unsupported import attribute"), "{unknown}");
    }

    #[test]
    fn a_deferred_namespace_evaluates_its_module_on_first_property_access() {
        let lines = run_graph(
            "m",
            &[
                (
                    "m",
                    "import defer * as d from './d'; import * as eager from './d2'; import defer * as again from './d';
                     console.log('start', d === again, Object.prototype.toString.call(d), Reflect.getPrototypeOf(d), typeof d.then, Symbol.toStringTag in d);
                     console.log('before', globalThis.log.join());
                     console.log(d.value, globalThis.log.join());",
                    &[("./d", "d"), ("./d2", "d2")],
                ),
                ("d", "globalThis.log.push('d'); export var value = 5;", &[]),
                ("d2", "globalThis.log = ['d2'];", &[]),
            ],
        );
        assert_eq!(lines, ["start true [object Deferred Module] null undefined true", "before d2", "5 d2,d"]);
    }

    #[test]
    fn a_module_imported_deferred_and_eagerly_runs_where_the_eager_import_stands() {
        let lines = run_graph(
            "m",
            &[
                ("m", "import defer * as a from './a'; import './b'; import './a'; console.log(globalThis.log.join());", &[("./a", "a"), ("./b", "b")]),
                ("a", "(globalThis.log ??= []).push('a');", &[]),
                ("b", "(globalThis.log ??= []).push('b');", &[]),
            ],
        );
        assert_eq!(lines, ["b,a"]);
    }

    #[test]
    fn a_deferred_namespace_of_an_async_module_throws_until_it_has_run() {
        let lines = run_graph(
            "m",
            &[
                (
                    "m",
                    "import defer * as d from './d'; console.log(d.value);",
                    &[("./d", "d")],
                ),
                ("d", "await 0; export var value = 'late';", &[]),
            ],
        );
        assert_eq!(lines, ["late"]);
    }

    #[test]
    fn a_hashbang_line_is_a_comment_in_a_module_and_exports_cannot_repeat_in_one_declaration() {
        assert_eq!(run_graph("m", &[("m", "#! interpreter\nconsole.log('ok');", &[])]), ["ok"]);
        let error = graph_error("m", &[("m", "export var a, a;", &[])]);
        assert!(error.contains("duplicate export"), "{error}");
    }

    #[test]
    fn the_same_binding_through_two_star_exports_is_not_ambiguous() {
        let lines = run_graph(
            "m",
            &[
                ("m", "import { x } from './s'; import * as ns from './s'; console.log(x, Object.keys(ns).join());", &[("./s", "s")]),
                ("s", "export * from './a'; export * from './b';", &[("./a", "a"), ("./b", "b")]),
                ("a", "export { x } from './c';", &[("./c", "c")]),
                ("b", "export { x } from './c'; export var y = 1;", &[("./c", "c")]),
                ("c", "export var x = 7;", &[]),
            ],
        );
        assert_eq!(lines, ["7 x,y"]);
    }

    #[test]
    fn namespaces_are_exotic_and_uninitialized_exports_throw() {
        let lines = run_graph(
            "m",
            &[(
                "m",
                "import * as self from './m'; export let late = 1; export var early = 2;
                 const attempt = (f) => { try { f(); return 'ok'; } catch (e) { return e.constructor.name; } };
                 console.log(Object.getPrototypeOf(self), Object.isExtensible(self), Reflect.ownKeys(self).map(String).join());
                 console.log(attempt(() => { self.early = 3; }), attempt(() => { delete self.early; }), Reflect.set(self, 'early', 3), Reflect.deleteProperty(self, 'nothing'));
                 console.log(Reflect.defineProperty(self, 'early', { value: 2 }), Reflect.defineProperty(self, 'early', { value: 9 }), Reflect.defineProperty(self, Symbol('s'), { value: 1 }));
                 console.log(Object.prototype.toString.call(self), Reflect.getOwnPropertyDescriptor(self, 'early').writable);",
                &[("./m", "m")],
            ), ]);
        assert_eq!(
            lines,
            ["null false early,late,Symbol(Symbol.toStringTag)", "TypeError TypeError false true", "true false false", "[object Module] true"]
        );
    }

    #[test]
    fn an_exported_lexical_binding_is_uninitialized_until_its_declaration_ran() {
        let lines = run_graph(
            "m",
            &[
                ("m", "import { v, c } from './d'; console.log(v, typeof c);", &[("./d", "d")]),
                ("d", "import * as self from './d'; export let v = 5; export class c {} try { self.later; } catch (e) { console.log(e.constructor.name); } export let later = 1;", &[("./d", "d")]),
            ],
        );
        assert_eq!(lines, ["ReferenceError", "5 function"]);
    }

    #[test]
    fn an_async_module_does_not_hold_back_its_sibling() {
        let lines = run_graph(
            "m",
            &[
                ("m", "import './slow'; import { seen } from './fast'; console.log('main', seen);", &[("./slow", "slow"), ("./fast", "fast")]),
                ("slow", "globalThis.stage = 'before'; await 0; globalThis.stage = 'after';", &[]),
                ("fast", "export const seen = globalThis.stage;", &[]),
            ],
        );
        assert_eq!(lines, ["main before"]);
    }

    #[test]
    fn a_module_that_threw_rethrows_to_every_importer() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm
            .run_script(&host, "globalThis.pending = []; globalThis.__liora_host_import = undefined;")
            .unwrap();
        let modules = vec![
            ModuleSource { url: "m".into(), source: "import './bad'; console.log('unreachable');".into(), resolved: [("./bad".to_string(), "bad".to_string())].into_iter().collect() },
            ModuleSource { url: "bad".into(), source: "throw new RangeError('boom');".into(), resolved: Default::default() },
        ];
        let error = realm.run_modules(&host, "m", &modules).unwrap_err().to_string();
        assert!(error.contains("RangeError: boom"), "{error}");
        let again = realm.run_modules(&host, "bad", &modules[1..]).unwrap_err().to_string();
        assert!(again.contains("RangeError: boom"), "{again}");
        assert!(lines.take().is_empty());
    }

    #[test]
    fn import_helpers_exist_in_native_and_page_scripts_without_modules() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm.run_native_script(&host, "console.log(typeof __liora_dynamic_import);").expect("native runs");
        realm.run_script(&host, "console.log(typeof __liora_dynamic_import);").expect("runs");
        realm.run_script_named(&host, "page.js", "console.log(typeof __liora_dynamic_import); import('/x.js').catch(function (e) { console.log('rej', e.name); });").expect("runs");
        assert_eq!(lines.take(), ["function", "function", "function", "rej TypeError"]);
    }

    #[test]
    fn unlinked_imports_complete_when_the_host_finishes_them() {
        use crate::host::ImportRequestId;
        struct LoadingHost {
            lines: Rc<RefCell<Vec<String>>>,
            requests: RefCell<Vec<(String, String, u32)>>,
        }
        impl HostHooks for LoadingHost {
            fn print(&self, args: &[&str]) {
                self.lines.borrow_mut().push(args.join(" "));
            }
            fn import_module(&self, specifier: &str, referrer: &str, request: ImportRequestId) -> bool {
                self.requests.borrow_mut().push((specifier.to_string(), referrer.to_string(), request.0));
                true
            }
        }
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = LoadingHost { lines: lines.clone(), requests: RefCell::new(Vec::new()) };
        let mut realm = Realm::new();
        realm
            .run_script(
                &host,
                "import('./later.js').then(function (ns) { console.log('got', ns.value); }, function (e) { console.log('later rejected', e.name); });
                 import('./bad.js').then(function () { console.log('bad resolved'); }, function (e) { console.log('bad', e.name); });",
            )
            .expect("runs");
        assert!(lines.borrow().is_empty(), "imports wait for the host");
        let requests = host.requests.borrow().clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].0, "./later.js");
        assert_eq!(requests[0].1, "");
        // A later pump: the host fetched the first module, which awaits before it exports.
        realm
            .finish_import(
                &host,
                ImportRequestId(requests[0].2),
                Ok(vec![ModuleSource {
                    url: "https://example.test/later.js".to_string(),
                    source: "await null; export var value = 9;".to_string(),
                    resolved: Default::default(),
                }]),
            )
            .expect("finishes");
        realm.finish_import(&host, ImportRequestId(requests[1].2), Err("offline".to_string())).expect("finishes");
        assert_eq!(lines.take(), ["got 9", "bad TypeError"]);
    }

    /// Runs the file at `LIORA_T262_FILE` the way the test262 runner does, and
    /// prints the stack of an exception it throws.
    #[test]
    #[ignore]
    fn t262_probe_prints_the_exception_stack() {
        let Ok(path) = std::env::var("LIORA_T262_FILE") else { return };
        let source = std::fs::read_to_string(path).expect("read test");
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm.enable_test262();
        let result = realm.run_script(&host, &source);
        eprintln!("PROBE result={:?}", result.as_ref().err().map(|e| e.to_string().chars().take(200).collect::<String>()));
        eprintln!("PROBE stack={:?}", realm.last_exception_stack().map(|s| s.chars().take(200).collect::<String>()));
        eprintln!("PROBE R={:?}", realm.get_global("R"));
    }

    #[test]
    fn top_level_constructors_refer_to_one_function_object() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm
            .run_script(
                &host,
                "function T(m) { var P = T.prototype; R = [Object.getPrototypeOf(this) === P, this instanceof T].join(','); }\nnew T('x');",
            )
            .expect("runs");
        assert_eq!(realm.get_global("R"), Value::String(JsStr::from("true,true".to_string())));
    }

    #[test]
    fn promise_all_over_tasks_that_await_imports_resolves_the_awaiting_function() {
        use crate::host::ImportRequestId;
        struct LoadingHost {
            lines: Rc<RefCell<Vec<String>>>,
            requests: RefCell<Vec<u32>>,
        }
        impl HostHooks for LoadingHost {
            fn print(&self, args: &[&str]) {
                self.lines.borrow_mut().push(args.join(" "));
            }
            fn import_module(&self, _specifier: &str, _referrer: &str, request: ImportRequestId) -> bool {
                self.requests.borrow_mut().push(request.0);
                true
            }
        }
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = LoadingHost { lines: lines.clone(), requests: RefCell::new(Vec::new()) };
        let mut realm = Realm::new();
        realm
            .run_modules(
                &host,
                "https://example.test/main.js",
                &[ModuleSource {
                    url: "https://example.test/main.js".to_string(),
                    source: "var log = function (m) { console.log(m); };
                             var tasks = ['a', 'b'].map(function (name) { return (async function () { await import('./' + name + '.js'); })(); });
                             async function l() { await Promise.all(tasks.map(function (x) { return x.then(function () { log('task'); }); })); log('resolved'); }
                             l();"
                        .to_string(),
                    resolved: Default::default(),
                }],
            )
            .expect("module runs");
        let requests = host.requests.borrow().clone();
        assert_eq!(requests.len(), 2);
        for id in requests {
            realm.finish_import(&host, ImportRequestId(id), Ok(vec![ModuleSource { url: format!("https://example.test/{id}.js"), source: "export var v = 1;".to_string(), resolved: Default::default() }])).expect("finishes");
        }
        let got = lines.take();
        assert_eq!(got.last().map(String::as_str), Some("resolved"), "{got:?}");
    }

    #[test]
    fn async_functions_resume_when_host_finishes_their_imports_later() {
        use crate::host::ImportRequestId;
        struct LoadingHost {
            lines: Rc<RefCell<Vec<String>>>,
            requests: RefCell<Vec<u32>>,
        }
        impl HostHooks for LoadingHost {
            fn print(&self, args: &[&str]) {
                self.lines.borrow_mut().push(args.join(" "));
            }
            fn import_module(&self, _specifier: &str, _referrer: &str, request: ImportRequestId) -> bool {
                self.requests.borrow_mut().push(request.0);
                true
            }
        }
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = LoadingHost { lines: lines.clone(), requests: RefCell::new(Vec::new()) };
        let mut realm = Realm::new();
        realm
            .run_modules(
                &host,
                "https://example.test/main.js",
                &[ModuleSource {
                    url: "https://example.test/main.js".to_string(),
                    source: "async function l() { var parts = await Promise.all([import('./a.js'), import('./b.js')]); console.log('resolved', parts.length); }
                             l(); console.log('started');"
                        .to_string(),
                    resolved: Default::default(),
                }],
            )
            .expect("module runs");
        assert_eq!(lines.take(), ["started"]);
        let requests = host.requests.borrow().clone();
        assert_eq!(requests.len(), 2);
        for (index, id) in requests.iter().enumerate() {
            let url = format!("https://example.test/{}.js", if index == 0 { "a" } else { "b" });
            realm
                .finish_import(
                    &host,
                    ImportRequestId(*id),
                    Ok(vec![ModuleSource { url, source: "export var v = 1;".to_string(), resolved: Default::default() }]),
                )
                .expect("finishes");
        }
        assert_eq!(lines.take(), ["resolved 2"]);
    }

    #[test]
    fn async_functions_resume_after_promise_all_settles_later_host_work() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm
            .run_modules(
                &host,
                "https://example.test/main.js",
                &[ModuleSource {
                    url: "https://example.test/main.js".to_string(),
                    source: "globalThis.resolvers = []; var ps = [new Promise(function (r) { resolvers.push(r); }), new Promise(function (r) { resolvers.push(r); })];
                             async function l() { var values = await Promise.all(ps); console.log('resolved', values.join(',')); }
                             l(); console.log('started');"
                        .to_string(),
                    resolved: Default::default(),
                }],
            )
            .expect("module runs");
        assert_eq!(lines.take(), ["started"]);
        realm.run_script(&host, "resolvers[0](1); resolvers[1](2);").expect("host resolves");
        assert_eq!(lines.take(), ["resolved 1,2"]);
    }

    #[test]
    fn promise_all_resolves_when_imports_finish_in_reverse_order_with_checkpoints() {
        use crate::host::ImportRequestId;
        struct LoadingHost {
            lines: Rc<RefCell<Vec<String>>>,
            requests: RefCell<Vec<u32>>,
        }
        impl HostHooks for LoadingHost {
            fn print(&self, args: &[&str]) {
                self.lines.borrow_mut().push(args.join(" "));
            }
            fn import_module(&self, _specifier: &str, _referrer: &str, request: ImportRequestId) -> bool {
                self.requests.borrow_mut().push(request.0);
                true
            }
        }
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = LoadingHost { lines: lines.clone(), requests: RefCell::new(Vec::new()) };
        let mut realm = Realm::new();
        realm
            .run_modules(
                &host,
                "https://example.test/main.js",
                &[ModuleSource {
                    url: "https://example.test/main.js".to_string(),
                    source: "var log = function (m) { console.log(m); };
                             var tasks = ['a', 'b'].map(function (name) { return (async function () { await import('./' + name + '.js'); })(); });
                             async function l() { await Promise.all(tasks.map(function (x) { return x.then(function () { log('task'); }); })); log('resolved'); }
                             l();"
                        .to_string(),
                    resolved: Default::default(),
                }],
            )
            .expect("module runs");
        let requests = host.requests.borrow().clone();
        for id in requests.into_iter().rev() {
            realm
                .finish_import(&host, ImportRequestId(id), Ok(vec![ModuleSource { url: format!("https://example.test/{id}.js"), source: "export var v = 1;".to_string(), resolved: Default::default() }]))
                .expect("finishes");
            realm.perform_microtask_checkpoint(&host).expect("checkpoint");
        }
        let got = lines.take();
        assert_eq!(got.last().map(String::as_str), Some("resolved"), "{got:?}");
    }

    #[test]
    fn last_exception_stack_lists_named_frames() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        let result = realm.run_script_named(
            &host,
            "page.js",
            "function inner() { throw new TypeError('boom'); }\nfunction outer() { inner(); }\nouter();",
        );
        assert!(result.is_err());
        let stack = realm.last_exception_stack().expect("a stack");
        assert!(stack.starts_with("TypeError: boom"), "{stack}");
        assert!(stack.contains("at inner (page.js:1:"), "{stack}");
        assert!(stack.contains("at outer (page.js:2:"), "{stack}");
    }

    #[test]
    fn module_frames_name_the_module_url() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        let url = "https://example.test/mod.js";
        let source = "var a = 1;\nexport function f() {\n  return a;\n}\nfunction g() {\n  var q = {};\n  q.h.i();\n}\nexport function run() { g(); }\nrun();\n";
        let _ = realm.run_modules(&host, url, &[ModuleSource { url: url.to_string(), source: source.to_string(), resolved: Default::default() }]);
        let stack = realm.last_exception_stack().expect("a stack");
        assert!(stack.contains("at g (https://example.test/mod.js:7:3)"), "{stack}");
        assert!(stack.contains("at run (https://example.test/mod.js:9:25)"), "{stack}");
    }

    #[test]
    fn classic_scripts_import_linked_modules_through_the_import_map() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm
            .run_modules(
                &host,
                "https://example.test/dep.js",
                &[ModuleSource {
                    url: "https://example.test/dep.js".to_string(),
                    source: "export var value = 7;".to_string(),
                    resolved: Default::default(),
                }],
            )
            .expect("dep runs");
        realm
            .run_script(&host, "import('https://example.test/dep.js').then(function (ns) { console.log('classic', ns.value); });")
            .expect("runs");
        assert_eq!(lines.take(), ["classic 7"]);
    }

    #[test]
    fn chained_async_modules_settle_in_dependency_order() {
        let lines = run_graph(
            "main",
            &[
                ("main", "import { a } from './a.js'; import { b } from './b.js'; console.log('main', a, b);", &[("./a.js", "a"), ("./b.js", "b")]),
                ("a", "import { b } from './b.js'; var a = await Promise.resolve(b + 1); export { a };", &[("./b.js", "b")]),
                ("b", "var t = await new Promise(function (r) { r(10); }); export var b = t * 2;", &[]),
            ],
        );
        assert_eq!(lines, ["main 21 20"]);
    }

    #[test]
    fn default_values_see_parameters_before_imports() {
        let lines = run_graph(
            "main",
            &[
                ("main", "import { a as t } from './a.js'; function f(t, i = t[1]) { return i; } var g = function (t, i = t[1]) { return i; }, h = (t, i = t[1]) => i, o = { m(t, i = t[1]) { return i; } }; class C { m({ t }, i = t[1]) { return i; } } console.log(t, f([0, 1]), g([0, 2]), h([0, 3]), o.m([0, 4]), new C().m({ t: [0, 5] }));", &[("./a.js", "a")]),
                ("a", "export var a = 'import';", &[]),
            ],
        );
        assert_eq!(lines, ["import 1 2 3 4 5"]);
    }

    #[test]
    fn top_level_await_settles_before_importers_run() {
        let lines = run_graph(
            "main",
            &[
                ("main", "import { v } from './waits.js'; console.log('main', v);", &[("./waits.js", "waits")]),
                ("waits", "console.log('before'); var v = await Promise.resolve(5); console.log('after', v); export { v };", &[]),
            ],
        );
        assert_eq!(lines, ["before", "after 5", "main 5"]);
    }

    #[test]
    fn import_meta_and_dynamic_import_resolve_through_the_module() {
        let lines = run_graph(
            "https://example.test/dir/main.js",
            &[
                (
                    "https://example.test/dir/main.js",
                    "import './dep.js';
                     console.log(import.meta.url);
                     console.log(typeof import.meta.resolve, import.meta.resolve('./dep.js'));
                     import('./dep.js').then(function (ns) { console.log('dep', ns.value); });
                     import('./missing.js').catch(function (e) { console.log('missing', e instanceof TypeError); });",
                    &[("./dep.js", "https://example.test/dir/dep.js")],
                ),
                ("https://example.test/dir/dep.js", "export var value = 42;", &[]),
            ],
        );
        assert_eq!(lines, ["https://example.test/dir/main.js", "function https://example.test/dir/dep.js", "missing true", "dep 42"]);
    }

    #[test]
    fn module_throws_report_positions_in_the_module_source() {
        let host = Capture(Rc::new(RefCell::new(Vec::new())));
        let mut realm = Realm::new();
        realm.run_script(&host, "var warmup = 1;\nvar other = 2;").unwrap();
        let sources = vec![ModuleSource {
            url: "entry".to_string(),
            source: "import './inner';\nconsole.log('ran');".to_string(),
            resolved: [("./inner".to_string(), "inner".to_string())].into_iter().collect(),
        }, ModuleSource {
            url: "inner".to_string(),
            source: "export const a = 1;\nfunction boom() {\n  throw new TypeError('in module');\n}\nboom();".to_string(),
            resolved: Default::default(),
        }];
        let error = realm.run_modules(&host, "entry", &sources).unwrap_err().to_string();
        assert!(error.contains("(at 3:"), "{error}");
        assert!(error.contains("TypeError('in module');"), "{error}");
    }

    #[test]
    fn modules_link_live_bindings_defaults_namespaces_and_reexports() {
        let lines = run_graph(
            "main",
            &[
                (
                    "main",
                    "import count, { bump, n as value } from './counter';
                     import * as all from './counter';
                     import { twice } from './util';
                     console.log(value, count());
                     bump();
                     console.log(value, all.n, twice(value), Object.keys(all).join(','), String(all[Symbol.toStringTag]));
                     try { value = 1; } catch (e) { console.log(e instanceof TypeError); }
                     console.log(typeof this, function (value) { return value; }(9));",
                    &[("./counter", "counter"), ("./util", "util")],
                ),
                (
                    "counter",
                    "export let n = 1;
export function bump() { n += 1; }
export default function () { return n * 10; }",
                    &[],
                ),
                ("util", "import { n } from './counter';
export const twice = x => x * 2;
export { n as counted };
export * from './counter';", &[("./counter", "counter")]),
            ],
        );
        assert_eq!(lines, ["1 10", "2 2 4 bump,default,n Module", "true", "undefined 9"]);
    }

    #[test]
    fn module_cycles_see_hoisted_functions_and_top_level_await_runs_in_order() {
        let lines = run_graph(
            "a",
            &[
                ("a", "import { b } from './b';
export function a() { return 'a'; }
console.log('a runs', b());", &[("./b", "b")]),
                ("b", "import { a } from './a';
export function b() { return 'b'; }
console.log('b runs', a());", &[("./a", "a")]),
            ],
        );
        assert_eq!(lines, ["b runs a", "a runs b"]);
        let lines = run_graph(
            "main",
            &[
                ("main", "import { v } from './slow';
console.log('main', v);", &[("./slow", "slow")]),
                ("slow", "export let v = 1;
v = await Promise.resolve(2);
console.log('slow');", &[]),
            ],
        );
        assert_eq!(lines, ["slow", "main 2"]);
    }

    #[test]
    fn array_from_async_awaits_iterables_and_array_likes() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm
            .run_script(
                &host,
                "(async function () {
                    async function* g() { yield 1; yield 2; }
                    console.log((await Array.fromAsync(g(), x => x * 2)).join());
                    console.log((await Array.fromAsync([Promise.resolve(3), 4])).join());
                    console.log((await Array.fromAsync({ length: 2, 0: 'a', 1: Promise.resolve('b') })).join());
                    console.log(Array.fromAsync.name, Array.fromAsync.length, await Array.fromAsync(null).catch(e => e instanceof TypeError));
                })();",
            )
            .expect("runs");
        assert_eq!(lines.take(), ["2,4", "3,4", "a,b", "fromAsync 1 true"]);
    }

    #[test]
    fn text_is_refused_by_the_rules_of_the_grammar() {
        let lines = run(&["#!a script\nconsole.log('first');", include_str!("tests/syntax_rules.js")]);
        assert_eq!(lines, ["first", "5 6 7 2 p", "ran function", "true true false true", "use strict 1", "2"]);
    }

    #[test]
    fn template_strings_are_frozen() {
        assert_eq!(run(&["\
            function tag(s) { return s; }
            function place() { return tag`a${1}\\n`; }
            var s = place(), raw = Object.getOwnPropertyDescriptor(s, 'raw');
            console.log(Object.isFrozen(s), Object.isFrozen(s.raw), Object.keys(s).join(), raw.enumerable, raw.writable, raw.configurable, s === place());
            s[0] = 'b'; s.raw[1] = 'c'; console.log(s[0], s.raw[1]);
        "]), ["true true 0,1 false false false true", "a \\n"]);
    }

    #[test]
    fn private_names_belong_to_their_class_in_templates_and_over_scripts() {
        assert_eq!(run(&[include_str!("tests/private_scopes.js")]), ["1:2,1:3,1:4", "later field true inner field", "SyntaxError"]);
    }

    #[test]
    fn subclasses_of_builtins_fill_and_construct_through_their_own_methods() {
        assert_eq!(run(&[include_str!("tests/subclass_fill.js")]), [
            "2 string x,y",
            "4 true 2 4",
            "true true true true",
            "true true true true true",
            "set 1",
            "add 1",
            "key 1",
            "1",
            "resolve",
        ]);
    }

    #[test]
    fn functions_have_their_own_keys_from_the_start() {
        assert_eq!(run(&[include_str!("tests/function_keys.js")]), [
            "length+name+prototype has, length+name lacks, length+name+prototype+m has, length+name+prototype has, length+name lacks, length+name lacks",
            "true,false,false false,false,false true,false,false",
            "true true",
            "TypeError",
        ]);
    }

    #[test]
    fn variables_win_over_the_names_of_builtins() {
        let expected = [
            "2,mine,1,text,floor,parsed,object 11 12 13 27 1",
            "undefined undefined function",
            "4,own [1],a+extra,number 5",
            "true,m,1 true,m,1 true,m,1 true,m,1 true,m,1 true,m,1 true,m,1",
        ];
        assert_eq!(run(&[include_str!("tests/names.js")]), expected);
    }

    #[test]
    fn builtins_follow_the_protocols_pages_check() {
        assert_eq!(run(&[include_str!("tests/protocols.js")]), [] as [&str; 0]);
    }

    #[test]
    fn intl_formats_numbers_dates_plurals_and_lists() {
        let lines = run(&[r#"
            console.log(new Intl.NumberFormat('en-US').format(1234567.891));
            console.log(new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(-42.5));
            console.log(new Intl.NumberFormat('en', { style: 'percent' }).format(0.256), new Intl.NumberFormat('en', { notation: 'compact' }).format(15300));
            var d = new Date(Date.UTC(2026, 10, 27, 15, 4, 5));
            console.log(new Intl.DateTimeFormat('en-US').format(d), Intl.DateTimeFormat().resolvedOptions().timeZone);
            console.log(new Intl.DateTimeFormat('en-US', { dateStyle: 'long', timeStyle: 'short' }).format(d));
            console.log(new Intl.DateTimeFormat('ko-KR', { year: 'numeric', month: 'long', day: 'numeric' }).format(d));
            console.log(new Intl.PluralRules('en', { type: 'ordinal' }).select(22), new Intl.RelativeTimeFormat('en', { numeric: 'auto' }).format(-1, 'day'));
            console.log(new Intl.ListFormat('en').format(['a', 'b', 'c']), ['b', 'a10', 'a9'].sort(new Intl.Collator('en', { numeric: true }).compare).join());
            console.log(Intl.getCanonicalLocales('EN-us')[0], new Intl.Locale('ko').maximize().toString(), Object.prototype.toString.call(Intl));
        "#]);
        assert_eq!(
            lines,
            [
                "1,234,567.891",
                "-$42.50",
                "26% 15K",
                "11/27/2026 UTC",
                "November 27, 2026 at 3:04 PM",
                "2026\u{b144} 11\u{c6d4} 27\u{c77c}",
                "two yesterday",
                "a, b, and c a9,a10,b",
                "en-US ko-Kore-KR [object Intl]",
            ]
        );
    }
}

#[cfg(test)]
mod heap_limit_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Lines(Rc<RefCell<Vec<String>>>);

    impl HostHooks for Lines {
        fn print(&self, args: &[&str]) {
            self.0.borrow_mut().push(args.join(" "));
        }
    }

    #[test]
    fn passing_the_heap_limit_throws_a_catchable_range_error() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Lines(lines.clone());
        let mut realm = Realm::new();
        realm.set_heap_limit(Some(1 << 20));
        realm
            .run_script(
                &host,
                "var caught = 0; try { var a = []; for (var i = 0; ; i++) a.push({ x: i, s: 'padding' + i }); } catch (e) { caught = e.name === 'RangeError' ? 1 : 0; } console.log(caught);",
            )
            .expect("the RangeError is caught, so the script finishes");
        assert_eq!(lines.take(), ["1"]);
    }

    #[test]
    fn allocating_on_past_the_limit_stops_the_run_without_aborting_the_process() {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Lines(lines.clone());
        let mut realm = Realm::new();
        realm.set_heap_limit(Some(1 << 20));
        let result = realm.run_script(
            &host,
            "while (true) { try { var b = []; for (var j = 0; ; j++) b.push({ x: j, s: 'padding' + j }); } catch (e) {} }",
        );
        let error = result.expect_err("the run is terminated past the slack");
        assert!(error.to_string().contains("heap limit exceeded"), "{error}");
    }
}

#[cfg(test)]
mod gc_mark_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Silent;

    impl HostHooks for Silent {
        fn print(&self, _args: &[&str]) {}
    }

    fn collect(realm: &mut Realm) -> crate::runtime::heap::gc::GcStats {
        realm.collect(&mut |_| Vec::new())
    }

    #[test]
    fn a_rooted_value_is_marked_until_it_is_unrooted() {
        let mut realm = Realm::new();
        let base = collect(&mut realm).objects;
        let value = Value::Object(realm.heap.alloc_object());
        assert_eq!(collect(&mut realm).objects, base, "an unreferenced object is not reachable");
        let root = realm.root(&value);
        assert_eq!(collect(&mut realm).objects, base + 1, "a rooted object is reachable");
        realm.unroot(root);
        assert_eq!(collect(&mut realm).objects, base);
    }

    #[test]
    fn a_rooted_object_keeps_its_properties_and_prototype_reachable() {
        let mut realm = Realm::new();
        let base = collect(&mut realm).objects;
        let proto = realm.heap.alloc_object();
        let object = realm.heap.alloc_object_with_prototype(Some(proto));
        let child = realm.heap.alloc_object();
        realm.heap.set_prop(object, "child", Value::Object(child));
        let _root = realm.root(&Value::Object(object));
        assert_eq!(collect(&mut realm).objects, base + 3);
    }

    #[test]
    fn script_garbage_is_not_marked() {
        let host = Silent;
        let mut realm = Realm::new();
        realm
            .run_script(&host, "var keep = {}; for (var i = 0; i < 2000; i++) { var junk = { i: i, a: [i] }; }")
            .expect("runs");
        let stats = collect(&mut realm);
        assert!(stats.total_objects > stats.objects + 2000 || std::env::var_os("LIORA_GC_STRESS").is_some(), "{stats:?}");
        assert!(stats.bytes_after < stats.bytes_before || std::env::var_os("LIORA_GC_STRESS").is_some(), "{stats:?}");
    }

    #[test]
    fn a_proxy_answers_for_what_inherits_from_it() {
        let mut realm = Realm::new();
        let source = r#"
            var seen = [];
            var p = new Proxy({ plain: 5 }, {
                get(t, k, r) { if (typeof k === 'string') seen.push(k + (r === o)); return k === 'tag' ? 'got' : t[k]; },
                has(t, k) { return k === 'tag'; }
            });
            var o = Object.create(p); o.own = 1;
            var out = [o.tag, o.own, o.plain, o['t' + 'ag'], 'tag' in o, 'own' in o, 'none' in o, o.none];
            class G { set() {} } Object.setPrototypeOf(G.prototype, p);
            function F() {} F.prototype = p;
            out.push(new G().tag, typeof new G().set, new F().tag);
            var bare = Object.create(new Proxy({ get own() { return this.mine; } }, {})); bare.mine = 3;
            out.push(bare.own);
            out = out.join() + '|' + seen.slice(0, 4).join();
        "#;
        realm.run_script(&Silent, source).expect("runs");
        assert_eq!(realm.get_global("out").to_string(), "got,1,5,got,true,true,false,,got,function,got,3|tagtrue,plaintrue,tagtrue,nonetrue");
    }

    #[test]
    fn the_host_names_what_an_object_lacks() {
        struct Names;
        impl HostHooks for Names {
            fn print(&self, _args: &[&str]) {}
            fn named(&self, _object: usize, key: &str, _heap: &mut crate::runtime::Heap) -> Option<Value> {
                (key == "found").then_some(Value::Int(7))
            }
        }
        let mut realm = Realm::new();
        let global = realm.heap_mut().global_object();
        realm.heap_mut().ask_host_for_names(global);
        let source = "var out = [typeof found, found + 1, globalThis.found, 'found' in globalThis, 'other' in globalThis, typeof other, globalThis.other]; \
            try { other; } catch (e) { out.push(e.name); } found = 2; out.push(found, (function () { return found; })()); out = out.join();";
        realm.run_script(&Names, source).expect("runs");
        assert_eq!(realm.get_global("out").to_string(), "number,8,7,true,false,undefined,,ReferenceError,2,2");
    }

    #[test]
    fn a_running_script_does_not_pile_up_its_garbage() {
        let mut realm = Realm::new();
        let source = r#"
            var sum = 0;
            class Node { constructor(i) { this.i = i; this.list = [i, { i }]; } get value() { return this.list[1].i; } }
            function* count(n) { for (var i = 0; i < n; i++) yield new Node(i); }
            function run(depth) {
                var keep = new Node(7), read = () => keep.value, weak = new WeakMap([[keep, { held: 5 }]]);
                if (depth) return run(depth - 1) + read();
                for (const node of count(60000)) { var text = 'n' + node.i; sum += node.value; }
                return read() + weak.get(keep).held + text.length;
            }
            var out = run(3) + '|' + sum;
        "#;
        realm.run_script(&Silent, source).expect("runs");
        assert_eq!(realm.get_global("out").to_string(), "39|1799970000");
        assert!(realm.heap.objects_in_use() < 150_000, "{} object slots", realm.heap.objects_in_use());
    }

    #[test]
    fn a_short_script_is_compiled_once() {
        let host = Silent;
        let mut realm = Realm::new();
        realm.run_script(&host, "var n = 0; function tick() { n++; if (n === 3) throw new Error('three'); }").expect("runs");
        realm.run_script_named(&host, "timer", "tick();").expect("runs");
        let functions = realm.program.chunks.len();
        realm.run_script_named(&host, "timer", "tick();").expect("runs");
        assert_eq!(realm.program.chunks.len(), functions);
        assert!(realm.run_script_named(&host, "timer", "tick();").expect_err("throws").to_string().contains("three"));
        realm.run_script_named(&host, "timer", "tick();").expect("runs on after an error");
        assert_eq!(realm.get_global("n").to_string(), "4");
    }

    #[test]
    fn classes_and_patterns_at_the_top_level_reach_later_scripts() {
        assert_eq!(survives("class B { static s = 2; } class C extends B { v() { return C.s; } }", "var out = new C().v() + B.name"), "2B");
        assert_eq!(survives("const { a, b: [c, ...d], e = 5, ...r } = { a: 1, b: [2, 3, 4], f: 6 }, z = 7; var [q] = [8];", "var out = [a, c, d, e, r.f, z, q].join()"), "1,2,3,4,5,6,7,8");
    }

    /// Runs `source`, collects, and returns the global `out` that `check` then sets.
    fn survives(source: &str, check: &str) -> String {
        let host = Silent;
        let mut realm = Realm::new();
        realm.run_script(&host, source).expect("runs");
        for _ in 0..2 {
            collect(&mut realm);
            // Freed slots are handed out again: anything freed too early shows.
            realm.run_script(&host, "for (var i = 0; i < 300; i++) { var junk = function () { return i; }; junk.x = [i, new Map([[i, {}]]), new Set([i]), new Date(i), Promise.resolve({ i })]; }").expect("fills");
        }
        realm.run_script(&host, check).expect("checks");
        realm.get_global("out").to_string()
    }

    #[test]
    fn what_scripts_can_reach_survives() {
        assert_eq!(survives("var c = (function () { var n = { v: 41 }; return function () { return ++n.v; }; })();", "var out = c()"), "42");
        assert_eq!(survives("function* g() { var o = { v: 1 }; yield o; yield o.v + 1; } var it = g(); it.next();", "var out = it.next().value"), "2");
        assert_eq!(survives("var m = new Map([[{ k: 1 }, [7]]]); var walk = m.entries();", "var out = walk.next().value[1][0]"), "7");
        assert_eq!(survives("var a = [1]; a.name = { t: 'x' }; var p = Object.create(a);", "var out = p.name.t + p[0]"), "x1");
        assert_eq!(survives("var b = (function (x) { return this.v + x.v; }).bind({ v: 2 }, { v: 3 });", "var out = b()"), "5");
        assert_eq!(survives("var t = new Uint8Array([4, 5]); var o = { get v() { return t[1]; } };", "var out = o.v"), "5");
        assert_eq!(survives("var F = new Function('return function () { return [9]; }'); var f = F(); F = null;", "var out = f()[0]"), "9");
        assert_eq!(survives("var e = eval('(function () { return function () { return { v: 6 }; }; })()');", "var out = e().v"), "6");
        assert_eq!(survives("class A { #p = { v: 8 }; static s = [1]; get p() { return this.#p.v; } } var x = new A();", "var out = x.p + A.s[0]"), "9");
    }

    #[test]
    fn a_pending_promise_keeps_what_waits_for_it() {
        let source = "var got; var go; (async function () { var o = { v: 3 }; var add = await new Promise(function (r) { go = r; }); got = o.v + add; })();";
        assert_eq!(survives(source, "go(4); Promise.resolve().then(function () {}).then(function () { out = got; }); var out;"), "7");
        let all = "var go; var sum; Promise.all([new Promise(function (r) { go = r; }), 2]).then(function (v) { sum = v[0] + v[1]; });";
        assert_eq!(survives(all, "go(5); var out; Promise.resolve().then(function () {}).then(function () {}).then(function () { out = sum; });"), "7");
    }

    #[test]
    fn weak_maps_hold_values_only_while_the_key_lives() {
        let source = "var w = new WeakMap(); var k = {}; var link = {}; w.set(k, link); w.set(link, { v: 5 }); link = null;";
        assert_eq!(survives(source, "var out = w.get(w.get(k)).v"), "5");
        let host = Silent;
        let mut realm = Realm::new();
        realm.run_script(&host, "var w = new WeakMap();").expect("runs");
        let base = collect(&mut realm);
        realm.run_script(&host, "(function () { for (var i = 0; i < 100; i++) { var k = {}; w.set(k, { k }); } })();").expect("runs");
        assert!(collect(&mut realm).objects < base.objects + 20, "the entries went with their keys");
    }
}

#[cfg(test)]
mod frame_name_tests {
    use super::*;

    struct Quiet;
    impl HostHooks for Quiet {
        fn print(&self, _args: &[&str]) {}
    }

    #[test]
    fn frames_keep_the_name_of_the_script_they_were_compiled_from() {
        let mut realm = Realm::new();
        let _ = realm.run_script_named(&Quiet, "a.js", "var f = function named() { throw new TypeError('x'); };\nvar g = () => { throw new TypeError('y'); };\nfunction h() { f(); }\nvar k = () => g();");
        let _ = realm.run_script_named(&Quiet, "b.js", "h();");
        let stack = realm.last_exception_stack().expect("a stack");
        assert!(stack.contains("at named (a.js:1:"), "{stack}");
        assert!(!stack.contains("<anonymous>"), "{stack}");
        let _ = realm.run_script_named(&Quiet, "c.js", "var k2 = new Function('throw new TypeError(\"z\")');\nk2();");
        let stack = realm.last_exception_stack().expect("a stack");
        assert!(stack.contains("at new Function:2:"), "{stack}");
    }
}
