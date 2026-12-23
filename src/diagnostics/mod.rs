pub mod codes;
pub mod error;
pub mod span;

pub use codes::{ErrorCategory, ErrorCode};
pub use error::{Diagnostic, Severity, callee_not_function_diagnostic, vm_error_to_diagnostic};
pub use span::{Position, Span};

/// `text` without terminal colour codes.
pub fn without_colors(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().find(char::is_ascii_alphabetic);
        } else {
            out.push(c);
        }
    }
    out
}
