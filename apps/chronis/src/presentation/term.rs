//! The write boundary for terminal text (ADR-024 §11). Human stdout and all
//! stderr go through `out_line` / `err_line` / `err_text` (or the `outln!` /
//! `errln!` macros); TOON and JSON writers do not.

use std::{
    borrow::Cow,
    io::{self, Write},
};

/// Replaces every C0 control, DEL and C1 control (Unicode `Cc`) with `?`.
pub fn sanitize(s: &str) -> Cow<'_, str> {
    replace_controls(s, false)
}

/// As [`sanitize`], but keeps `\n` for multi-line texts whose line breaks
/// are part of the message format.
pub fn sanitize_keep_newlines(s: &str) -> Cow<'_, str> {
    replace_controls(s, true)
}

fn replace_controls(s: &str, keep_newline: bool) -> Cow<'_, str> {
    let bad = |c: char| c.is_control() && !(keep_newline && c == '\n');
    if !s.chars().any(bad) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.chars().map(|c| if bad(c) { '?' } else { c }).collect())
}

/// Writes one line to stdout; any control character in it becomes `?`.
pub fn out_line(line: &str) {
    write_line(&mut io::stdout().lock(), &sanitize(line));
}

/// Writes one line to stderr; any control character in it becomes `?`.
pub fn err_line(line: &str) {
    write_line(&mut io::stderr().lock(), &sanitize(line));
}

/// Writes a possibly multi-line text to stderr, keeping its line breaks.
pub fn err_text(text: &str) {
    write_line(&mut io::stderr().lock(), &sanitize_keep_newlines(text));
}

fn write_line(w: &mut impl Write, line: &str) {
    // A closed pipe (`cn list | head`) is not worth a panic.
    let _ = writeln!(w, "{line}");
}

/// `println!` through the sanitizer.
#[macro_export]
macro_rules! outln {
    () => {
        $crate::presentation::term::out_line("")
    };
    ($($arg:tt)*) => {
        $crate::presentation::term::out_line(&format!($($arg)*))
    };
}

/// `eprintln!` through the sanitizer.
#[macro_export]
macro_rules! errln {
    ($($arg:tt)*) => {
        $crate::presentation::term::err_line(&format!($($arg)*))
    };
}

#[cfg(test)]
#[path = "term_tests.rs"]
mod tests;
