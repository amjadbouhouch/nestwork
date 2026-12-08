//! Prints the fixed PowerShell script that installs Rayfish on Windows
//! elevated (`nest_ui::install::WINDOWS_SCRIPT`), for the release job:
//! `install.ps1 -WithRayfish` runs the same text after one UAC prompt.
//! `cargo run -q -p nest-ui --example rayfish_windows_script`.

fn main() {
    print!("{}", nest_ui::install::WINDOWS_SCRIPT);
}
