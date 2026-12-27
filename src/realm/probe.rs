//! What tests of the compiler and the heap ask of a script: what it printed, and how many
//! objects it left on the heap.

use super::Realm;
use crate::host::HostHooks;
use std::cell::RefCell;
use std::rc::Rc;

struct Capture(Rc<RefCell<Vec<String>>>);

impl HostHooks for Capture {
    fn print(&self, args: &[&str]) {
        self.0.borrow_mut().push(args.join(" "));
    }
}

/// What `function f() { body }` returns, as text, and the objects its call made that were still
/// on the heap before the next collection.
pub(crate) fn run(body: &str) -> (String, usize) {
    let lines = Rc::new(RefCell::new(Vec::new()));
    let host = Capture(lines.clone());
    let mut realm = Realm::new();
    realm.run_script(&host, "0;").expect("runs");
    realm.collect(&mut |_| Vec::new());
    let base = realm.collect(&mut |_| Vec::new()).total_objects;
    let source = format!("function f() {{ {body} }} console.log(String(f()));");
    realm.run_script(&host, &source).expect("runs");
    let made = realm.collect(&mut |_| Vec::new()).total_objects.saturating_sub(base);
    let printed = lines.borrow().join("|");
    (printed, made)
}

/// Collecting at every allocation leaves no count to compare.
pub(crate) fn stressed() -> bool {
    std::env::var_os("LIORA_GC_STRESS").is_some()
}
