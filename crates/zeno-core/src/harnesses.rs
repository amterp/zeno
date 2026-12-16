//! The harness catalog and where its adapters ship, as the rest of the core reaches them.

pub use zeno_adapters::catalog;
pub use zeno_adapters::install::extras_beside;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_bundle_keeps_its_adapters_in_its_resources() {
        assert_eq!(
            extras_beside(Path::new("/Applications/Zeno.app/Contents/MacOS/zeno-cli")),
            Path::new("/Applications/Zeno.app/Contents/Resources/extras")
        );
        assert_eq!(
            extras_beside(Path::new("/home/me/.zeno/daemon/0.12.0/zeno")),
            Path::new("/home/me/.zeno/daemon/0.12.0/extras")
        );
        assert_eq!(
            extras_beside(Path::new(
                "/Applications/Zeno.app/Contents/Library/ZenoDaemon.app/Contents/MacOS/\
                 zeno-daemon"
            )),
            Path::new("/Applications/Zeno.app/Contents/Resources/extras"),
            "the daemon's helper application reads the app's"
        );
    }
}
