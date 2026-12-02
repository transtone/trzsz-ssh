//! Version strings, mirroring `tssh/version.go`.

/// The crate version, e.g. `0.1.28`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `tssh -v`: the short version number.
pub fn short() -> String {
    format!("trzsz ssh {VERSION}")
}

/// `tssh -V`: the detailed version info.
///
/// Go appends the VCS revision that the Go toolchain records; a cargo build has
/// no equivalent, so the implementation is named instead.
pub fn detailed() -> String {
    format!("trzsz ssh {VERSION} (rust {})", env!("CARGO_PKG_NAME"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_is_the_go_shape() {
        assert!(short().starts_with("trzsz ssh "), "{}", short());
        assert!(short().ends_with(VERSION), "{}", short());
    }

    #[test]
    fn detailed_names_the_implementation() {
        assert!(detailed().contains(VERSION));
        assert!(detailed().contains("rust"));
    }
}
