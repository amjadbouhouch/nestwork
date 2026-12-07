//! The raw-mode panic hook (slice S7). Its own test binary: a panic hook is
//! process-global.

use std::io;
use std::sync::{Arc, Mutex};

use nest_core::term::{self, RawMode, Terminal};

#[derive(Clone, Default)]
struct FakeTerm(Arc<Mutex<Vec<&'static str>>>);

impl Terminal for FakeTerm {
    fn enter_raw(&self) -> io::Result<()> {
        self.0.lock().unwrap().push("enter");
        Ok(())
    }
    fn leave_raw(&self) -> io::Result<()> {
        self.0.lock().unwrap().push("leave");
        Ok(())
    }
}

#[test]
fn panic_on_another_thread_restores_raw_mode_while_the_guard_lives() {
    let t = FakeTerm::default();
    let raw = RawMode::new(t.clone());
    term::install_panic_hook(raw.restorer());
    let _scope = raw.enter().unwrap();
    // A panicking worker (like a tokio task) does not unwind the thread that
    // holds the guard; the hook must restore anyway.
    let joined = std::thread::spawn(|| panic!("worker panicked")).join();
    assert!(joined.is_err());
    assert!(!raw.is_raw());
    assert_eq!(*t.0.lock().unwrap(), ["enter", "leave"]);
}
