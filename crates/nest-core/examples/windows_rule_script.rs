//! Prints the fixed script that adds the Windows Firewall rule
//! `Nestwork-Mesh-In` (`nest_core::services::host_fw::WINDOWS_RULE_SCRIPT`),
//! for the install-script render step: `install.ps1` runs the same text
//! elevated. `cargo run -q -p nest-core --example windows_rule_script`.

fn main() {
    print!("{}", nest_core::services::host_fw::WINDOWS_RULE_SCRIPT);
}
