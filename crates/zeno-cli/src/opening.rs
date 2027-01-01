//! Opening another window: asked of the app that is running, or, with none, by starting it. And
//! closing one, which is only ever asked of the app running.
//!
//! Every window of an install is a window of one process (mip/0006-one-process.md, Fencil:
//! one-process-for-all-windows), so a running
//! app is asked for a window (`AskForWindow`) and opens it beside the ones it has. Only when no
//! app of this install answers - none is running, or the one running predates being asked - does
//! this start one, and then wait for its endpoint. That half is a deliberate exception to "every
//! command is a request the keyboard also sends" rather than an oversight: a request has to
//! reach a running core, and the point of it is that there may not be one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use zeno_daemon_proto::install;
use zeno_proto::{AskForWindow, AskToCloseWindow, Request, Response, Window, request, response};

use crate::{Trouble, dial, environment};

/// How long to wait for a new window to bind its endpoint.
///
/// A cold launch has to start the app, reach a daemon - starting one if none answers - and open
/// a socket per pane it shows, so this is generous. It is a deadline against a launch that
/// failed rather than a budget a good one spends: a warm second window answers in about a
/// second.
const PATIENCE: Duration = Duration::from_secs(30);

/// How often to look for it, which is a compromise nobody notices either way.
const INTERVAL: Duration = Duration::from_millis(100);

/// Where to look for a window override, for a test that must not launch the developer's app.
pub const APP_PATH: &str = "ZENO_APP";

/// What tells the new window that somebody asked for it.
///
/// Read on the other side by `launchIsFresh`. A flag rather than an environment variable for the
/// same reason `--home` is one: `open` hands the app its own environment, and the app is started
/// through Launch Services, which hands over launchd's.
pub const FRESH: &str = "--fresh";

/// A window that opened: its name, and the socket of the app it is in.
///
/// The name is what says which window; the socket reaches the app, whichever of its windows is
/// meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub window: String,
    pub socket: String,
}

/// What a new window opens onto, when the caller says: its first tab on one machine, or a tab
/// another window holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Onto {
    pub daemon: Option<String>,
    pub tab: Option<String>,
}

impl Onto {
    fn is_said(&self) -> bool {
        self.daemon.is_some() || self.tab.is_some()
    }
}

/// Opens another window, onto tabs of its own or onto what `onto` says, and hands back what it is
/// called once it is open.
///
/// Waiting for it rather than answering at once is the difference between a command a script can
/// use and one it has to poll after.
pub fn another_window(
    environment: &BTreeMap<String, String>,
    socket: Option<&str>,
    onto: &Onto,
) -> Result<Opened, Trouble> {
    open_a_window(environment, socket, true, None, onto)
}

/// Brings back a closed window - `name`, or the one closed last - onto the tabs it kept.
///
/// The same act as [`another_window`] with the arrangement chosen differently: a window somebody
/// asked for takes one nothing has ever held, and this takes the closed window's own.
pub fn the_closed_window(
    environment: &BTreeMap<String, String>,
    socket: Option<&str>,
    name: Option<&str>,
) -> Result<Opened, Trouble> {
    open_a_window(environment, socket, false, name, &Onto::default())
}

fn open_a_window(
    environment: &BTreeMap<String, String>,
    socket: Option<&str>,
    fresh: bool,
    name: Option<&str>,
    onto: &Onto,
) -> Result<Opened, Trouble> {
    if let Some(socket) = socket {
        return ask_the_app_at(socket, environment, fresh, name, onto);
    }
    if let Some(opened) = ask_a_running_app(environment, fresh, name, onto)? {
        return Ok(opened);
    }
    if onto.is_said() {
        // None running: started as a plain launch is, which reopens its windows, and then asked.
        // A machine or a tab is something the running app is asked about, never a launch's
        // arguments.
        launch(environment, false, None)?;
        return ask_a_running_app(environment, fresh, name, onto)?.ok_or_else(|| {
            Trouble::Refused(
                "Zeno was started, and did not take the request for a window, so none was \
                 opened. Its run log says why."
                    .to_string(),
            )
        });
    }
    let socket = launch(environment, fresh, name)?;
    let window = name.map(str::to_string).or_else(|| windows_open(&socket, environment).ok()?.0);
    Ok(Opened { window: window.unwrap_or_default(), socket })
}

/// Asks a running app of this install for the window, and waits for it to open. Nothing when no
/// app here takes the request: none answers, or every one belongs to another install or
/// predates being asked. An app that says it is this install's and refuses is answered with its
/// refusal, since no other app could take the request in its place.
fn ask_a_running_app(
    environment: &BTreeMap<String, String>,
    fresh: bool,
    name: Option<&str>,
    onto: &Onto,
) -> Result<Option<Opened>, Trouble> {
    for socket in apps(environment) {
        let Ok((_, before, window)) = windows_open(&socket, environment) else { continue };
        let ours = window.install == install::INSTALL;
        if !ours && !window.install.is_empty() {
            continue;
        }
        if !dial::shows_the_daemon(&socket, &window, environment) {
            continue;
        }
        if let Some(name) = name
            && before.contains(name)
        {
            return Ok(Some(Opened { window: name.to_string(), socket }));
        }
        let asked = asking_for(install::INSTALL, fresh, name, onto);
        match dial::ask(&asked, Some(&socket), environment) {
            Ok(Response { payload: Some(response::Payload::Ok(_)) }) => {}
            Ok(Response { payload: Some(response::Payload::Failure(failure)) }) if ours => {
                return Err(Trouble::Refused(failure.reason));
            }
            // An app too old to say its install, which may be another install's or from before
            // windows shared a process: the next is asked, and failing every one the app is
            // started.
            _ => continue,
        }
        return awaited(&socket, environment, &before, name).map(Some);
    }
    Ok(None)
}

/// Asks the app at the socket the caller named, and no other: starting one, or asking the app
/// this runs in, would open the window in a Zeno the caller did not mean. Which install it is
/// does not matter, since naming it says which.
fn ask_the_app_at(
    socket: &str,
    environment: &BTreeMap<String, String>,
    fresh: bool,
    name: Option<&str>,
    onto: &Onto,
) -> Result<Opened, Trouble> {
    let (_, before, window) = windows_open(socket, environment)?;
    if let Some(name) = name
        && before.contains(name)
    {
        return Ok(Opened { window: name.to_string(), socket: socket.to_string() });
    }
    match dial::ask(&asking_for(&window.install, fresh, name, onto), Some(socket), environment)? {
        Response { payload: Some(response::Payload::Ok(_)) } => {
            awaited(socket, environment, &before, name)
        }
        Response { payload: Some(response::Payload::Failure(failure)) } => {
            Err(Trouble::Refused(failure.reason))
        }
        _ => Err(Trouble::Refused(format!(
            "the Zeno at {socket} did not say whether it would open a window"
        ))),
    }
}

fn asking_for(install: &str, fresh: bool, name: Option<&str>, onto: &Onto) -> Request {
    Request::new(request::Payload::AskForWindow(AskForWindow {
        install: install.to_string(),
        fresh,
        name: name.unwrap_or_default().to_string(),
        daemon: onto.daemon.clone().unwrap_or_default(),
        tab: onto.tab.clone().unwrap_or_default(),
        ..AskForWindow::default()
    }))
}

fn awaited(
    socket: &str,
    environment: &BTreeMap<String, String>,
    before: &BTreeSet<String>,
    name: Option<&str>,
) -> Result<Opened, Trouble> {
    opened_in(socket, environment, before, name).ok_or_else(|| {
        Trouble::Unreachable(format!(
            "the Zeno at {socket} was asked for a window and none opened within {PATIENCE:?}. It \
             may still be opening - `zeno window` lists the windows there are - and if not, the \
             app's run log says why."
        ))
    })
}

/// An app the caller can reach, if one of this install is already running.
pub(crate) fn live_socket(environment: &BTreeMap<String, String>) -> Option<String> {
    apps(environment).into_iter().find(|socket| {
        windows_open(socket, environment).is_ok_and(|(_, _, window)| {
            window.install == install::INSTALL
                && dial::shows_the_daemon(socket, &window, environment)
        })
    })
}

/// A daemon can commit the workspace before the app has opened the window or placed its tab.
/// Confirm the exact window through the same command socket a follow-up command will use.
pub(crate) fn await_daemon_window(
    environment: &BTreeMap<String, String>,
    socket: &str,
    name: &str,
) -> Result<(), Trouble> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if window_has_tab(socket, environment, name, remaining) {
            return Ok(());
        }
        std::thread::sleep(INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
    Err(Trouble::Unanswered(format!(
        "the daemon created {name}, but the Zeno at {socket} did not make it addressable \
         within {PATIENCE:?}. Run `zeno window list` to see whether it has opened."
    )))
}

/// Whether the app at `socket` can answer for `name` and has placed a tab in it.
fn window_has_tab(
    socket: &str,
    environment: &BTreeMap<String, String>,
    name: &str,
    remaining: Duration,
) -> bool {
    if remaining.is_zero() {
        return false;
    }
    let request = crate::read_window().for_window(name);
    matches!(
        dial::ask_within(&request, Some(socket), environment, remaining / 2),
        Ok(Response { payload: Some(response::Payload::Window(window)) })
            if window.name == name
                && window.view.as_deref().is_some_and(|view| !view.tab_id.is_empty())
    )
}

/// The apps to ask, the one this command is running in first.
fn apps(environment: &BTreeMap<String, String>) -> Vec<String> {
    let mut apps: Vec<String> = environment
        .get(environment::WINDOW_SOCKET)
        .filter(|socket| !socket.is_empty())
        .cloned()
        .into_iter()
        .collect();
    for socket in dial::candidates(environment) {
        if !apps.contains(&socket) {
            apps.push(socket);
        }
    }
    apps
}

/// The window answering at `socket`, and every window open in its app: the one answering, and
/// the others it lists as open. Every window of an app is a window of one process, so the names
/// are enough, whatever the socket is called - a devenv pane's is not named for a pid.
fn windows_open(
    socket: &str,
    environment: &BTreeMap<String, String>,
) -> Result<(Option<String>, BTreeSet<String>, Window), Trouble> {
    let answer = dial::ask(&crate::read_window(), Some(socket), environment)?;
    let Some(response::Payload::Window(window)) = answer.payload else {
        return Err(Trouble::Refused(format!("the Zeno at {socket} did not say what it holds")));
    };
    let mut open: BTreeSet<String> = window
        .windows
        .iter()
        .filter(|other| other.pid != 0)
        .map(|other| other.name.clone())
        .collect();
    let answering = (!window.name.is_empty()).then(|| window.name.clone());
    open.extend(answering.clone());
    Ok((answering, open, window))
}

/// The window that opened in the app at `socket`: `name` once it is open and holds a tab, or the
/// first window open there that was not before.
fn opened_in(
    socket: &str,
    environment: &BTreeMap<String, String>,
    before: &BTreeSet<String>,
    name: Option<&str>,
) -> Option<Opened> {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if let Ok((_, open, _)) = windows_open(socket, environment) {
            let found = match name {
                Some(name) => open.contains(name).then(|| name.to_string()),
                None => open.difference(before).next().cloned(),
            };
            if let Some(window) = found {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if window_has_tab(socket, environment, &window, remaining) {
                    return Some(Opened { window, socket: socket.to_string() });
                }
            }
        }
        std::thread::sleep(INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
    None
}

/// Closes a window - `name`, or the one this command is about - and hands back its name once the
/// app lists it closed.
///
/// The app is asked, and closes the window as its close button would. Waiting for it, as opening
/// does, so a script can reopen it on the next line. It is seen closed from another window open
/// beside it, because a read naming a closed window is still answered as that window.
pub fn close_a_window(
    environment: &BTreeMap<String, String>,
    socket: Option<&str>,
    name: Option<&str>,
) -> Result<String, Trouble> {
    let about = |request: Request| match name {
        Some(name) => request.for_window(name),
        None => request,
    };
    let (target, beside) = match dial::ask(&about(crate::read_window()), socket, environment)? {
        Response { payload: Some(response::Payload::Window(window)) } => {
            let beside =
                window.windows.iter().find(|other| other.pid != 0).map(|other| other.name.clone());
            (window.name, beside)
        }
        Response { payload: Some(response::Payload::Failure(failure)) } => {
            return Err(Trouble::Refused(failure.reason));
        }
        _ => return Err(Trouble::Refused("the app did not say which window this is".to_string())),
    };
    let asked =
        Request::new(request::Payload::AskToCloseWindow(AskToCloseWindow {})).for_window(&target);
    if let Response { payload: Some(response::Payload::Failure(failure)) } =
        dial::ask(&asked, socket, environment)?
    {
        return Err(Trouble::Refused(failure.reason));
    }
    let Some(beside) = beside else {
        // Only reachable for a window already closed with none open beside it, which an app
        // that is running does not have.
        return Ok(target);
    };
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        let read = crate::read_window().for_window(&beside);
        if let Ok(Response { payload: Some(response::Payload::Window(window)) }) =
            dial::ask(&read, socket, environment)
            && window.windows.iter().any(|other| other.name == target && other.pid == 0)
        {
            return Ok(target);
        }
        std::thread::sleep(INTERVAL);
    }
    Err(Trouble::Unreachable(format!(
        "the app was asked to close {target} and it was still open after {PATIENCE:?}. A sheet \
         asking something may be holding the window open; `zeno window list` says whether it \
         closed since."
    )))
}

/// Starts the app, and hands back the socket it binds.
fn launch(
    environment: &BTreeMap<String, String>,
    fresh: bool,
    name: Option<&str>,
) -> Result<String, Trouble> {
    // The app this would start shows its windows.
    if let Some(home) = environment::zeno_home(environment)
        && Path::new(&home).join(environment::HEADLESS_MARK).exists()
    {
        return Err(Trouble::Refused(format!(
            "{home} belongs to a headless Zeno, which is not running, so no window was opened. \
             Start it again with --headless"
        )));
    }
    let app = bundle(environment)?;

    // Read before launching, so that the new one is the one that was not here. Comparing paths
    // rather than counting: a window quitting while this runs would otherwise make the count
    // land back where it started and this wait forever.
    let before: Vec<String> = dial::candidates(environment);

    // `-n` is the whole request: without it macOS activates the copy that is already running
    // and no second process starts, which would look exactly like a launch that did nothing.
    //
    // Through `open` rather than by running the executable, because a window is a GUI app and
    // Launch Services is what makes one: activation, the Dock, and which application macOS
    // charges a permission prompt to.
    //
    // `env_clear` on `open` itself, on the same terms and for the same measured reason as the
    // daemon's launch (`zeno-daemon-client`'s `launch`, and `observations/macos-26.4.1.md`
    // section 8): `open` hands the app *its own* environment, so without this every variable
    // the caller held reaches the new window - and the caller is usually a pane, which carries
    // `ZENO_PANE`, `ZENO_SOCKET` and a `ZENO_DAEMON_SOCKET` naming a daemon. That is the
    // bug `a_28YgGqYq7` fixed arriving through a third door, and it is invisible, because the
    // window opens and works.
    //
    // Cleared, the new window gets what launchd gives any GUI process, which is what a window
    // opened from the Dock gets. So the one thing it cannot then work out for itself travels
    // as an argument.
    let mut opening = Command::new("/usr/bin/open");
    opening.env_clear().arg("-n").arg("-a").arg(&app);
    opening.arg("--args");
    // `--fresh` when somebody asked for a window rather than for the one they closed. A window
    // Zeno comes back to opens onto the tabs it was left on; a new one has to open onto tabs of
    // its own, since the tabs the window it was asked from is showing are panes the daemon lets
    // one bridge draw at a time. It also takes an arrangement of its own either way - the
    // difference is whether that arrangement is one nothing has ever held.
    if fresh {
        opening.arg(FRESH);
    }
    if let Some(name) = name {
        opening.arg("--window").arg(name);
    }
    if let Some(home) = environment::zeno_home(environment) {
        opening.arg("--home").arg(home);
    }
    let started = opening.status();
    match started {
        Ok(status) if status.success() => {}
        Ok(status) => {
            return Err(Trouble::Refused(format!(
                "opening {} exited {}, so no window was made. Try it by hand to see what macOS \
                 says about the bundle.",
                app.display(),
                status.code().unwrap_or(-1)
            )));
        }
        Err(error) => {
            return Err(Trouble::Refused(format!(
                "`open` could not be run ({error}), so no window was made. It is part of macOS \
                 at /usr/bin/open."
            )));
        }
    }

    appeared(environment, &before).ok_or_else(|| {
        Trouble::Unreachable(format!(
            "a Zeno was started from {} and no new window answered within {PATIENCE:?}. It may \
             still be coming up - `zeno window list` says which windows are listening. If none \
             appeared, the app failed to launch and said why on its own stderr.",
            app.display()
        ))
    })
}

/// The first endpoint that is listening and was not there before.
fn appeared(environment: &BTreeMap<String, String>, before: &[String]) -> Option<String> {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        // Answered rather than merely present: the app binds its socket partway through
        // starting up, and a caller handed the path a moment too early would dial nothing.
        for (path, answer) in dial::survey(environment, &crate::read_window()) {
            if answer.is_ok() && !before.contains(&path) {
                return Some(path);
            }
        }
        std::thread::sleep(INTERVAL);
    }
    None
}

/// The application bundle this command came out of.
///
/// The CLI ships inside the bundle, so the app to start is the one this binary is sitting in -
/// which is right whichever copy answered: the app's own, or the Homebrew link into
/// /Applications, since resolving that link lands in the same place. A caller that means a
/// different app says so with `$ZENO_APP`.
fn bundle(environment: &BTreeMap<String, String>) -> Result<PathBuf, Trouble> {
    if let Some(named) = environment.get(APP_PATH).filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(named));
    }

    let executable = std::env::current_exe().map_err(|error| {
        Trouble::Refused(format!(
            "this command cannot find its own path ({error}), so it cannot say which Zeno to \
             open. Name one with ${APP_PATH}."
        ))
    })?;
    // Resolved, because the copy on somebody's PATH is usually a link: Homebrew's points into
    // /Applications and the app's own points into the bundle it staged.
    let resolved = std::fs::canonicalize(&executable).unwrap_or(executable);

    enclosing_bundle(&resolved).ok_or_else(|| {
        Trouble::Refused(format!(
            "this `zeno` is at {}, which is not inside a zeno.app - so there is no app for \
             it to open a second window of. That is what a build tree looks like: run `./dev \
             --bundle` and open that, or name one with ${APP_PATH}.",
            resolved.display()
        ))
    })
}

/// The nearest `.app` this path sits inside.
///
/// Its own function so a test can say what it is testing without a bundle on disk.
pub fn enclosing_bundle(executable: &Path) -> Option<PathBuf> {
    executable
        .ancestors()
        .find(|ancestor| {
            ancestor.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        })
        .map(Path::to_path_buf)
}
