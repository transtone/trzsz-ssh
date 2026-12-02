//! Prints which language the picker will speak, and why.
//!
//! `cargo run --example lang_probe` — handy when a user reports the wrong
//! language: it shows what `TSSH_LANG`, the POSIX locale and the operating
//! system resolve to.

fn main() {
    println!("detected: {:?}", tssh::i18n::Lang::current());
    for name in ["TSSH_LANG", "LC_ALL", "LC_MESSAGES", "LANG"] {
        match std::env::var(name) {
            Ok(value) => println!("  {name} = {value:?}"),
            Err(_) => println!("  {name} = <unset>"),
        }
    }
}
