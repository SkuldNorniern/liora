//! What is known of the functions in the engine's own scripts before they are read.
//!
//! These scripts are installed at every start, and most of their functions never run. The tables
//! in `outlines` say where each body ends and which names it takes from outside, so that
//! installing a script passes over them. A script whose text no longer fits its table is read in
//! full; `cargo test write_outlines -- --ignored` makes the tables again.

use super::later::{LaterBody, LaterKind, LaterText};
use super::outlines;
use crate::diagnostics::{Position, Span};
use crate::realm::{ARRAY_ASYNC, ARRAY_SPEC, DISPOSABLE, SHADOW_REALM, GENERIC, INTL, TYPED_ARRAY, WASM_API, module::HELPERS};
use crate::runtime::heap::shapes;

pub(super) struct Body {
    /// Its first and last byte in the script.
    pub start: u32,
    pub end: u32,
    /// The lines it spans, and the column after it; within one line, its width.
    pub lines: u32,
    pub column: u32,
    pub ids: u32,
    pub has_arrow: bool,
    pub strict: bool,
    pub written_strict: bool,
    pub free: &'static str,
}

pub(super) struct Table {
    pub hash: u64,
    pub bodies: &'static [Body],
}

#[allow(long_running_const_eval)]
const fn hash(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let (mut hash, mut at) = (0xcbf2_9ce4_8422_2325u64, 0);
    while at < bytes.len() {
        hash = (hash ^ bytes[at] as u64).wrapping_mul(0x100_0000_01b3);
        at += 1;
    }
    hash
}

#[allow(long_running_const_eval)]
const fn fitting(script: &str, table: &'static Table) -> &'static [Body] {
    if hash(script) == table.hash { table.bodies } else { &[] }
}

#[allow(long_running_const_eval)]
static SCRIPTS: [(&str, &[Body]); 9] = [
    (HELPERS, const { fitting(HELPERS, &outlines::HELPERS) }),
    (GENERIC, const { fitting(GENERIC, &outlines::GENERIC) }),
    (ARRAY_SPEC, const { fitting(ARRAY_SPEC, &outlines::ARRAY_SPEC) }),
    (TYPED_ARRAY, const { fitting(TYPED_ARRAY, &outlines::TYPED_ARRAY) }),
    (INTL, const { fitting(INTL, &outlines::INTL) }),
    (ARRAY_ASYNC, const { fitting(ARRAY_ASYNC, &outlines::ARRAY_ASYNC) }),
    (DISPOSABLE, const { fitting(DISPOSABLE, &outlines::DISPOSABLE) }),
    (SHADOW_REALM, const { fitting(SHADOW_REALM, &outlines::SHADOW_REALM) }),
    (WASM_API, const { fitting(WASM_API, &outlines::WASM_API) }),
];

/// The table of the script that stands in a source at `shift`.
pub(super) struct Outline {
    bodies: &'static [Body],
    shift: u32,
}

impl Outline {
    pub fn of(source: &str, shift: usize) -> Option<Self> {
        #[cfg(test)]
        if tests::READ_IN_FULL.get() {
            return None;
        }
        let text = source.get(shift..)?;
        let (_, bodies) = SCRIPTS.iter().find(|(script, _)| text.starts_with(script))?;
        Some(Self { bodies, shift: shift as u32 })
    }

    /// The body that opens at `place`, unless it is the one being read, which ends at `end`.
    pub fn body(&self, place: Position, end: u32) -> Option<&'static Body> {
        let start = place.byte_offset.checked_sub(self.shift)?;
        let at = self.bodies.binary_search_by_key(&start, |body| body.start).ok()?;
        Some(&self.bodies[at]).filter(|body| body.end + self.shift != end)
    }
}

impl Body {
    fn after(&self, place: Position) -> Position {
        let column = if self.lines == 0 { place.column + self.column } else { self.column };
        Position::new(place.line + self.lines, column, place.byte_offset + (self.end - self.start))
    }

    /// The place of the brace that ends the body opening at `place`.
    pub fn closing(&self, place: Position) -> Position {
        let after = self.after(place);
        Position::new(after.line, after.column - 1, after.byte_offset - 1)
    }

    /// What the parser keeps of it. Whoever reads the function around it knows the `text`.
    pub fn later(&self, place: Position) -> LaterBody {
        LaterBody {
            span: Span::new(place, self.after(place)),
            text: LaterText {
                at: place,
                end: 0,
                kind: LaterKind::Expression,
                is_generator: false,
                is_async: false,
                in_generator: false,
                in_async: false,
                in_module: false,
                id: 0,
            },
            strict: self.strict,
            written_strict: self.written_strict,
            clashes: Box::default(),
            errors: None,
            free: self.free.split(' ').filter(|name| !name.is_empty()).map(shapes::name).collect(),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fmt::Write;

    thread_local! {
        static NOTED: RefCell<Option<Vec<(Position, LaterBody, (u32, bool))>>> = const { RefCell::new(None) };
    }

    pub fn note(body: &LaterBody, cost: (u32, bool)) {
        NOTED.with_borrow_mut(|noted| {
            if let Some(noted) = noted {
                noted.push((body.span.start, body.clone(), cost));
            }
        });
    }

    fn wrapped(script: &str) -> String {
        crate::driver::wrap_classic_script(script)
    }

    fn tables() -> String {
        let names = ["HELPERS", "GENERIC", "ARRAY_SPEC", "TYPED_ARRAY", "INTL", "ARRAY_ASYNC", "DISPOSABLE", "SHADOW_REALM", "WASM_API"];
        let mut out = String::from("//! Made by `cargo test write_outlines -- --ignored`.\n\nuse super::outline::{Body, Table};\n");
        for (name, (script, _)) in names.iter().zip(&SCRIPTS) {
            let source = wrapped(script);
            let shift = source.find(script).expect("script in its wrapper") as u32;
            NOTED.set(Some(Vec::new()));
            READ_IN_FULL.set(true);
            crate::frontend::Parser::new_later(&source, 2).parse().expect("script parses");
            READ_IN_FULL.set(false);
            let mut noted = NOTED.take().expect("bodies were noted");
            noted.retain(|(_, body, _)| body.clashes.is_empty() && body.errors.is_none());
            noted.sort_by_key(|(place, ..)| place.byte_offset);
            write!(out, "\npub(super) static {name}: Table = Table {{\n    hash: {},\n    bodies: &[\n", hash(script)).unwrap();
            for (place, body, (ids, has_arrow)) in noted {
                let end = body.span.end;
                let lines = end.line - place.line;
                let column = if lines == 0 { end.column - place.column } else { end.column };
                let free: Vec<String> = body.free.iter().map(|name| name.to_string()).collect();
                writeln!(
                    out,
                    "        Body {{ start: {}, end: {}, lines: {lines}, column: {column}, ids: {ids}, has_arrow: {has_arrow}, strict: {}, written_strict: {}, free: {:?} }},",
                    place.byte_offset - shift,
                    end.byte_offset - shift,
                    body.strict,
                    body.written_strict,
                    free.join(" "),
                )
                .unwrap();
            }
            out.push_str("    ],\n};\n");
        }
        out
    }

    thread_local! {
        pub static READ_IN_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn tables_fit_the_scripts() {
        assert!(tables() == include_str!("outlines.rs"), "run `cargo test write_outlines -- --ignored`");
    }

    #[test]
    #[ignore = "writes src/frontend/outlines.rs"]
    fn write_outlines() {
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/frontend/outlines.rs"), tables()).expect("outlines.rs is written");
    }

    #[test]
    fn passing_over_bodies_gives_the_same_tree() {
        for script in [ARRAY_ASYNC, DISPOSABLE, SHADOW_REALM, HELPERS, WASM_API] {
            let source = wrapped(script);
            let read = |in_full: bool| {
                READ_IN_FULL.set(in_full);
                let tree = format!("{:?}", crate::frontend::Parser::new_later(&source, 2).parse().expect("script parses"));
                READ_IN_FULL.set(false);
                // Every class read gets another number behind its private names.
                let mut parts = tree.split('@');
                let first = parts.next().unwrap_or_default().to_string();
                parts.fold(first, |all, part| all + part.trim_start_matches(|c: char| c.is_ascii_digit()))
            };
            assert!(read(true) == read(false));
        }
    }
}
