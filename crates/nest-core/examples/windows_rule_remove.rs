//! Prints the fixed script that removes the Windows Firewall rule
//! `Nestwork-Mesh-In` (`nest_core::services::host_fw::WINDOWS_RULE_REMOVE`),
//! for the install-script render step: `install.ps1 -Uninstall` runs the
//! same text elevated. `cargo run -q -p nest-core --example windows_rule_remove`.

fn main() {
    print!("{}", nest_core::services::host_fw::WINDOWS_RULE_REMOVE);
}
