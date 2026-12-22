//! What a pane is told about the window it is drawn in.
//!
//! Two variables, set by Zeno in the `env` of the very request that creates a pane, and the
//! whole of how a program inside one can drive its own window: which pane it is, and which
//! Zeno to tell. Spelled once, in `zeno-daemon-launch`, which the app sets them from and
//! this reads them through: a drift would leave every running pane under the old name, so an
//! agent asking which pane it is would silently act on whichever one has the keyboard.

pub use zeno_daemon_launch::environment::{
    BROWSER, BROWSER_VALUE, PANE_NAME, PANE_TOKEN, WINDOW_SOCKET,
};

/// Where Zeno writes down the daemons it starts, under its home.
pub fn daemon_records(home: &std::path::Path) -> std::path::PathBuf {
    home.join("state").join("daemons")
}

/// What a home a headless Zeno uses holds, written by the shell (`Headless.marker`).
pub(crate) const HEADLESS_MARK: &str = "state/headless";

/// The home of the headless Zeno whose app listens, or listened, at `socket`.
fn headless_home(socket: &str) -> Option<String> {
    let home = std::path::Path::new(socket).parent()?.parent()?;
    home.join(HEADLESS_MARK).exists().then(|| home.to_string_lossy().into_owned())
}

/// Where Zeno keeps everything that is its own rather than the user's.
///
/// The same rule `ZenoHome.swift` applies, reimplemented rather than asked for, because the
/// CLI is a separate program and there is nobody to ask before it has found a window. Kept to
/// one function so the duplication is one place a reader can compare.
///
/// A pane is not told `ZENO_HOME`, so one a headless Zeno made is known by the socket it was told
/// of. Its home stays its own once that app has quit: the default would be the person's Zeno.
pub fn zeno_home(environment: &std::collections::BTreeMap<String, String>) -> Option<String> {
    if let Some(explicit) = environment.get("ZENO_HOME").filter(|home| !home.is_empty()) {
        return Some(explicit.clone());
    }
    if let Some(home) = environment.get(WINDOW_SOCKET).and_then(|socket| headless_home(socket)) {
        return Some(home);
    }
    let home = environment.get("HOME").filter(|home| !home.is_empty())?;
    Some(format!("{}/.zeno", home.trim_end_matches('/')))
}
