//! Decision log: every discrete decision of the render path (regression branches and bounds,
//! limiter state changes, hold releases, decoder priming/skips/folds, timeline re-anchors), one
//! line each, so a run can be diffed against the instrumented Swift reference
//! (tools/aether-reference). Off unless `enable` was called.

use std::cell::RefCell;
use std::io::Write;

thread_local! {
    static SINK: RefCell<Option<Box<dyn Write>>> = const { RefCell::new(None) };
}

pub fn enable(w: Box<dyn Write>) { SINK.with(|s| *s.borrow_mut() = Some(w)); }

pub fn disable() {
    SINK.with(|s| { if let Some(mut w) = s.borrow_mut().take() { let _ = w.flush(); } });
}

#[inline]
pub fn log(line: impl FnOnce() -> String) {
    SINK.with(|s| {
        if let Some(w) = s.borrow_mut().as_mut() { let _ = writeln!(w, "{}", line()); }
    });
}
