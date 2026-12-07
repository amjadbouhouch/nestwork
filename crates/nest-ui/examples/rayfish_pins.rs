//! Prints the pinned Rayfish assets, one `name sha256` line each, for the
//! release job and the install-script render step:
//! `cargo run -q -p nest-ui --example rayfish_pins`.

fn main() {
    print!("{}", nest_ui::install::rayfish_pins());
}
