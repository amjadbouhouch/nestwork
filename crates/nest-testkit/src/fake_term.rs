//! A fake local terminal for raw-mode tests (S7): records every switch, needs
//! no TTY.

use std::io;
use std::sync::{Arc, Mutex};

use nest_core::term::Terminal;

/// Records `"enter"` / `"leave"` for each raw-mode switch. Clones share the log.
#[derive(Debug, Clone, Default)]
pub struct FakeTerm {
    log: Arc<Mutex<Vec<&'static str>>>,
    fail_enter: bool,
}

impl FakeTerm {
    pub fn new() -> Self {
        Self::default()
    }

    /// A terminal whose `enter_raw` fails (stdin is not a TTY).
    pub fn failing() -> Self {
        Self {
            fail_enter: true,
            ..Self::default()
        }
    }

    /// The switches so far, in order.
    pub fn log(&self) -> Vec<&'static str> {
        self.log.lock().unwrap().clone()
    }
}

impl Terminal for FakeTerm {
    fn enter_raw(&self) -> io::Result<()> {
        if self.fail_enter {
            return Err(io::Error::other("not a terminal"));
        }
        self.log.lock().unwrap().push("enter");
        Ok(())
    }

    fn leave_raw(&self) -> io::Result<()> {
        self.log.lock().unwrap().push("leave");
        Ok(())
    }
}
