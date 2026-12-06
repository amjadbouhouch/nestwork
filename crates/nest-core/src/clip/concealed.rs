//! Password-manager copy detection (macOS `org.nspasteboard.ConcealedType`). Slice S8. High review.
//!
//! The only file allowed to add `#![allow(unsafe_code)]` (checked by scripts/check.sh).
//! Gate macOS-only code with `#[cfg(target_os = "macos")]`; other OSes return false.
