//! A program with a `main` function, as `liora run` takes it: the file runs as a script of a
//! realm, so its top-level declarations live in the realm's global record, and then `main` is
//! called.

use super::Realm;
use crate::diagnostics::{Diagnostic, ErrorCode};
use crate::driver::DriverError;
use crate::host::HostHooks;
use crate::runtime::Value;
use crate::vm::tiering::JitTieringStats;

#[derive(Default)]
pub(super) struct RunSettings {
    pub(super) trace: bool,
    pub(super) jit: bool,
    pub(super) detect_loops: bool,
    pub(super) stats: Option<JitTieringStats>,
}

/// How a program runs.
#[derive(Default, Clone, Copy)]
pub struct ProgramOptions {
    pub trace: bool,
    pub jit: bool,
    pub detect_loops: bool,
    pub compat: bool,
    pub test262: bool,
    pub step_limit: Option<u64>,
}

const EXIT: &str = "__liora_exit__";

impl Realm {
    pub fn set_jit(&mut self, enabled: bool) {
        self.run.jit = enabled;
    }

    /// Runs `source` as a script, then its global `main`; gives what `main` returned and the
    /// tiering counters when the options asked for the JIT.
    pub fn run_program<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        source: &str,
        options: ProgramOptions,
    ) -> Result<(Value, Option<JitTieringStats>), DriverError> {
        self.run = RunSettings {
            trace: options.trace,
            jit: options.jit,
            detect_loops: options.detect_loops,
            stats: options.jit.then(JitTieringStats::default),
        };
        if options.test262 {
            self.enable_test262();
        }
        if options.compat {
            self.heap.init_compat_globals();
        }
        self.instruction_limit = options.step_limit;
        self.run_script(host, source)?;
        if !matches!(self.get_global("main"), Value::Function(_) | Value::DynamicFunction(_)) {
            return Err(DriverError::Diagnostic {
                diagnostics: vec![Diagnostic::error(ErrorCode::RunNoMain, "no main function found", None)],
                source: Some(source.to_string()),
            });
        }
        self.run_script(host, &format!("globalThis.{EXIT} = main();"))?;
        let value = self.get_global(EXIT);
        let global = self.heap.global_object();
        self.heap.delete_prop(global, EXIT);
        Ok((value, self.run.stats.take()))
    }
}
