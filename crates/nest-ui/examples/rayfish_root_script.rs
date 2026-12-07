//! Prints the fixed root script the macOS app runs to install Rayfish
//! (`nest_ui::install::root_script`), for the release job: `install.sh
//! --with-rayfish` runs the same text through sudo.
//! `cargo run -q -p nest-ui --example rayfish_root_script`.

fn main() {
    print!("{}", nest_ui::install::root_script());
}
