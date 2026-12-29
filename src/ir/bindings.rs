//! What lowering knows about a lexical binding at the point it compiles: whether it may still be
//! uninitialized there, and whether assignment to it is refused.

use crate::fast_hash::HashSet;
use std::rc::Rc;

pub const UNREADY: u8 = 1;
pub const CONSTANT: u8 = 2;
/// The name of a function expression in its own body: assignment is ignored, or throws in strict code.
pub const FIXED: u8 = 4;

/// Slot names, shared with the functions made from where they were noted.
#[derive(Clone, Default)]
pub struct Flags {
    unready: Rc<HashSet<String>>,
    constants: Rc<HashSet<String>>,
    fixed: Rc<HashSet<String>>,
}

impl Flags {
    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, u8)>) -> Self {
        let mut flags = Flags::default();
        for (name, bits) in pairs {
            flags.set(name, bits);
        }
        flags
    }

    pub fn set(&mut self, name: &str, bits: u8) {
        if bits & UNREADY != 0 {
            Rc::make_mut(&mut self.unready).insert(name.to_string());
        }
        if bits & CONSTANT != 0 {
            Rc::make_mut(&mut self.constants).insert(name.to_string());
        }
        if bits & FIXED != 0 {
            Rc::make_mut(&mut self.fixed).insert(name.to_string());
        }
    }

    pub fn clear_unready(&mut self, name: &str) {
        if self.unready.contains(name) {
            Rc::make_mut(&mut self.unready).remove(name);
        }
    }

    pub fn bits(&self, name: &str) -> u8 {
        u8::from(self.unready.contains(name)) * UNREADY | u8::from(self.constants.contains(name)) * CONSTANT | u8::from(self.fixed.contains(name)) * FIXED
    }

    pub fn is_unready(&self, name: &str) -> bool {
        self.unready.contains(name)
    }

    pub fn is_constant(&self, name: &str) -> bool {
        self.constants.contains(name)
    }

    pub fn is_fixed(&self, name: &str) -> bool {
        self.fixed.contains(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_follow_what_was_set_and_cleared() {
        let mut flags = Flags::from_pairs([("a", UNREADY | CONSTANT), ("b", CONSTANT)]);
        assert_eq!((flags.bits("a"), flags.bits("b"), flags.bits("c")), (3, 2, 0));
        let before = flags.clone();
        flags.clear_unready("a");
        assert_eq!((flags.bits("a"), before.bits("a")), (2, 3));
    }
}
