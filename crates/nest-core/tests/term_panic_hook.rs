//! The raw-mode panic hook (slice S7). Its own test binary: a panic hook is
//! process-global.

use nest_core::term::{self, RawMode};
use nest_testkit::fake_term::FakeTerm;

#[test]
fn panic_on_another_thread_restores_raw_mode_while_the_guard_lives() {
    let t = FakeTerm::new();
    let raw = RawMode::new(t.clone());
    term::install_panic_hook(raw.restorer());
    let _scope = raw.enter().unwrap();
    // A panicking worker (like a tokio task) does not unwind the thread that
    // holds the guard; the hook must restore anyway.
    let joined = std::thread::spawn(|| panic!("worker panicked")).join();
    assert!(joined.is_err());
    assert!(!raw.is_raw());
    assert_eq!(t.log(), ["enter", "leave"]);
}
