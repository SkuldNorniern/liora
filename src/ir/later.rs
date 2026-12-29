//! Makes the code of a function when it is first called.
//!
//! Until then a function whose body the parser dropped is a chunk without code that knows what
//! it captures. Closures of it exist by the time it runs, so the code has to capture just that.

use std::rc::Rc;

use super::bytecode::{BytecodeChunk, ConstEntry, LaterCode};
use super::lower::{LATER_BASE, compile_later};
use super::pipeline::lower_script;

impl LaterCode {
    /// The code of `chunk`, which this belongs to.
    pub fn code(&self, chunk: &BytecodeChunk) -> Rc<BytecodeChunk> {
        Rc::clone(self.made.get_or_init(|| {
            Rc::new(make(chunk).unwrap_or_else(|message| {
                let mut chunk = BytecodeChunk { later: None, ..refusal(&message) }.standing_for(chunk);
                chunk.capture_slots = Default::default();
                let _ = chunk.capture_slots.set(Box::default());
                chunk
            }))
        }))
    }
}

impl BytecodeChunk {
    /// This code as that of the function `stub`.
    fn standing_for(mut self, stub: &Self) -> Self {
        self.captured_names = stub.captured_names.clone();
        self.source_span = stub.source_span.clone();
        self.given_name = stub.given_name.clone();
        self.is_strict = stub.is_strict;
        self.length = stub.length;
        self.no_construct = stub.no_construct;
        self.derived_constructor = stub.derived_constructor;
        self.class_constructor = stub.class_constructor;
        self
    }
}

fn make(stub: &BytecodeChunk) -> Result<BytecodeChunk, String> {
    let functions = compile_later(stub).map_err(|error| error.to_string())?;
    let source = stub.source_span.as_ref();
    let mut made: Vec<Option<Rc<BytecodeChunk>>> = vec![None; functions.len()];
    // A function comes before those inside it.
    for (index, mut function) in functions.into_iter().enumerate().rev() {
        let mut chunk = match function.sealed.take() {
            Some(chunk) => *chunk,
            None => super::hir_to_bytecode(&function).chunk,
        };
        if let (Some(own), Some(source)) = (chunk.source_span.as_mut(), source) {
            own.text = source.text.clone();
            own.native = source.native;
        }
        for constant in &mut chunk.constants {
            if let ConstEntry::Function(inner) = constant {
                let inner = inner.checked_sub(LATER_BASE as usize).and_then(|inner| made.get(inner)?.clone());
                *constant = ConstEntry::Code(inner.ok_or("a function refers to one around it")?);
            }
        }
        if index > 0 {
            made[index] = Some(Rc::new(chunk));
            continue;
        }
        let mut chunk = chunk.standing_for(stub);
        if let Some(slots) = stub.capture_slots.get() {
            let slots: Option<Box<[_]>> =
                slots.iter().zip(&chunk.captured_names).map(|(&(outer, _), name)| Some((outer, chunk.slot_named(name)?))).collect();
            chunk.capture_slots = slots.ok_or("a captured variable has no place")?.into();
        }
        return Ok(chunk);
    }
    Err("no function".to_string())
}

/// Code that throws a `SyntaxError`.
fn refusal(message: &str) -> BytecodeChunk {
    let source = format!("function main() {{ throw new SyntaxError({message:?}); }}");
    let functions = crate::frontend::Parser::new(&source).parse().ok().and_then(|script| lower_script(&script).ok());
    let main = functions.and_then(|functions| functions.into_iter().find(|function| function.name.as_deref() == Some("main")));
    main.map(|main| super::hir_to_bytecode(&main).chunk).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use crate::frontend::Statement;
    use crate::frontend::ast::Script;

    fn padded(source: &str) -> String {
        source.replace("PAD", &format!("/*{}*/", "-".repeat(200)))
    }

    #[test]
    fn functions_made_when_called_work_like_others() {
        let source = padded(include_str!("later.js"));
        // A script without a name counts the two lines of the realm's wrapper.
        let line = source.lines().position(|line| line.contains("throw new Error('here')")).unwrap() + 3;
        assert_eq!(crate::realm::printed_by(&source), [format!("end {line}")]);
    }

    fn later(script: &Script) -> bool {
        script.body.iter().any(|statement| matches!(statement, Statement::FunctionDecl(f) if matches!(&*f.body, Statement::Later(_))))
    }

    #[test]
    fn bodies_are_dropped_unless_they_are_tied_to_their_place() {
        let of = |source: &str| later(&crate::driver::Driver::ast_later(&padded(source), 0).unwrap());
        assert!(of("function f() { PAD return a + b; }"));
        assert!(!of("function f() { return a + b; }"));
        assert!(!of("function f() { PAD return eval('a'); }"));
        assert!(!of("function f(o) { PAD with (o) a; }"));
    }

    #[test]
    fn errors_in_a_dropped_body_come_when_the_script_is_read() {
        for wrong in ["let a; let a;", "break;", "'use strict'; with (a) {}", "return () => { 'use strict'; var eval; };", "a +;", "function g() { continue; }"] {
            let source = padded(&format!("function f() {{ {wrong} PAD }}"));
            assert!(crate::driver::Driver::ast_later(&source, 0).is_err(), "{wrong}");
        }
        let source = padded("'use strict'; function f() { PAD arguments = 1; }");
        assert!(crate::driver::Driver::ast_later(&source, 0).is_err());
        let source = padded("function f(a, a) { PAD arguments = 1; }");
        assert!(crate::driver::Driver::ast_later(&source, 0).is_ok());
    }
}
