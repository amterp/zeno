//! The harness catalog and where its adapters ship, as the rest of the core reaches them.

pub use muster_adapters::catalog;
pub use muster_adapters::install::extras_beside;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_bundle_keeps_its_adapters_in_its_resources() {
        assert_eq!(
            extras_beside(Path::new("/Applications/Muster.app/Contents/MacOS/muster-cli")),
            Path::new("/Applications/Muster.app/Contents/Resources/extras")
        );
        assert_eq!(
            extras_beside(Path::new("/home/me/.muster/daemon/0.12.0/muster")),
            Path::new("/home/me/.muster/daemon/0.12.0/extras")
        );
        assert_eq!(
            extras_beside(Path::new(
                "/Applications/Muster.app/Contents/Library/MusterSessions.app/Contents/MacOS/\
                 muster-daemon"
            )),
            Path::new("/Applications/Muster.app/Contents/Resources/extras"),
            "the daemon's helper application reads the app's"
        );
    }
}
