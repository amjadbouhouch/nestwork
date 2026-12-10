//! Nestwork's Android library (`libnest_mobile.so`).
//!
//! It links Rayfish's mobile core, `ray-mobile`, unchanged, and re-exports it:
//! its UniFFI API (`Node`, `Status`, …) and its JNI entry point
//! (`Java_xyz_rayfish_android_RustlsInit_nativeInit`) are compiled into this one
//! library. UniFFI library mode then generates `uniffi/ray_mobile/ray_mobile.kt`,
//! which loads `nest_mobile`. Nestwork's own Android Rust goes beside it, here.
//! See docs/android-plan.md.

pub use ray_mobile;

/// Kept referenced so the linker never drops ray-mobile from the cdylib, even
/// before Nestwork adds code of its own here.
#[doc(hidden)]
pub fn _link_ray_mobile() -> fn(ray_mobile::RayError) -> String {
    ray_mobile::error_message
}
