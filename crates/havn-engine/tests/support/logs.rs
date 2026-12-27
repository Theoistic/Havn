//! What the engine logs, for the tests of what only the log tells.

#![allow(clippy::unwrap_used)]

use std::cell::RefCell;
use std::io;
use std::sync::Once;

thread_local! {
    /// What this test logged, while it listens.
    static HEARD: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

struct Heard;

impl io::Write for Heard {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        HEARD.with_borrow_mut(|heard| {
            if let Some(heard) = heard {
                heard.extend_from_slice(bytes);
            }
        });
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The warnings that are logged while `step` runs, a line each.
pub fn warnings(step: impl FnOnce()) -> Vec<String> {
    // One subscriber for all tests, each of which hears its own thread. With
    // one for each test, a warning first reached by a test that does not
    // listen could be switched off for the one that does.
    static LISTEN: Once = Once::new();
    LISTEN.call_once(|| {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(|| Heard)
            .init();
    });
    HEARD.set(Some(Vec::new()));
    step();
    let text = String::from_utf8(HEARD.take().unwrap()).unwrap();
    text.lines().map(str::to_owned).collect()
}
