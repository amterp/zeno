//! Files that a pane's `file://` links name, or that one of its rows stands for: which machine and
//! file each means, and bringing one to this machine for the Finder.
//!
//! A link carries the name of the host it was printed on. That is matched against what each
//! attached machine calls itself, since the name in the configuration can be any word.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::file_ref::FileKind;
use zeno_core::mirror::backend::PaneId;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as daemon_proto;
use zeno_ssh::copy::{End, Failure, Watch};
use zeno_ssh::{Remote, quoted};

use crate::copies;
use crate::ffi;
use crate::proto::{self, Event, PaneFile, Response, event};
use crate::session::machine_links::{self, NotCopied};
use crate::session::{self, WindowId};

/// How long a machine has to answer about its name or its files. A drag waits for this with the
/// button down.
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);

/// What each SSH machine calls itself, by its name here and its link.
type Names = HashMap<(String, String), Vec<String>>;

static NAMES: Mutex<Option<Names>> = Mutex::new(None);

/// A machine a window shows panes of.
struct Machine {
    /// Its SSH link's name, or empty for this machine.
    name: String,
    end: End,
    /// This machine's end of its link.
    link: String,
}

impl Machine {
    fn of(daemon: &DaemonId, remote: bool) -> Result<Machine, String> {
        if !remote {
            return Ok(Machine { name: String::new(), end: End::Here, link: String::new() });
        }
        let link = machine_links::link_of(daemon)?;
        Ok(Machine {
            name: daemon.to_string(),
            end: End::There {
                name: daemon.to_string(),
                remote: Remote::at_master(link.control_socket),
            },
            link: link.local_socket,
        })
    }

    fn ask(&self, script: String) -> Result<String, String> {
        let watch = Arc::new(Watch::default());
        let (answers, answered) = mpsc::channel();
        let (end, watching) = (self.end.clone(), Arc::clone(&watch));
        std::thread::Builder::new()
            .name("pane file".into())
            .spawn(move || {
                let _ = answers.send(end.shell(&script, &watching));
            })
            .map_err(|error| error.to_string())?;
        match answered.recv_timeout(ANSWERS_WITHIN) {
            Ok(Ok(said)) => Ok(said),
            Ok(Err(Failure::Failed(why) | Failure::Unknown(why))) => Err(why),
            Ok(Err(Failure::Canceled)) | Err(_) => {
                watch.cancel();
                Err(format!("{} did not answer", self.name))
            }
        }
    }

    /// What it calls itself. This machine is asked every time, since a Mac's name changes with
    /// the network it is on.
    fn names(&self) -> Result<Vec<String>, String> {
        let key = (self.name.clone(), self.link.clone());
        let known = || poison::lock(&NAMES, "machine names");
        if let Some(names) = known().get_or_insert_default().get(&key) {
            return Ok(names.clone());
        }
        let script = if self.name.is_empty() {
            "uname -n; /usr/sbin/scutil --get LocalHostName 2>/dev/null; true"
        } else {
            "uname -n; hostname -f 2>/dev/null; true"
        };
        let said = self.ask(script.to_string())?;
        let mut names: Vec<String> = said.lines().map(|line| line.trim().to_string()).collect();
        names.retain(|name| !name.is_empty());
        if !self.name.is_empty() {
            known().get_or_insert_default().insert(key, names.clone());
        }
        Ok(names)
    }

    fn file(&self, path: &str, folder: bool) -> PaneFile {
        PaneFile {
            machine: self.name.clone(),
            path: path.to_string(),
            folder,
            link: self.link.clone(),
        }
    }

    fn files(&self, paths: &[&str]) -> Result<Vec<PaneFile>, String> {
        let words: Vec<String> = paths.iter().map(|path| quoted(path)).collect();
        let said = self.ask(format!(
            "for path in {}; do if [ -d \"$path\" ]; then echo folder; elif [ -f \"$path\" ]; \
             then echo file; else echo neither; fi; done",
            words.join(" ")
        ))?;
        let kinds: Vec<&str> = said.lines().collect();
        if kinds.len() != paths.len() {
            return Err(format!("{} did not say what the links name", self.name));
        }
        paths
            .iter()
            .zip(kinds)
            .map(|(path, kind)| match kind {
                "folder" | "file" => Ok(self.file(path, kind == "folder")),
                _ if self.name.is_empty() => Err(format!("there is no file {path}")),
                _ => Err(format!("there is no file {path} on {}", self.name)),
            })
            .collect()
    }
}

/// How well a machine's name matches a link's host, the better one greater.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    /// One of the two has no domain, and the rest is the same.
    Short,
    Exact,
}

/// How well `host`, from a link, matches the best of `names`. Two different domains do not match.
fn matches(host: &str, names: &[String]) -> Option<Match> {
    let first = |name: &str| name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let short =
        |name: &String| (!host.contains('.') || !name.contains('.')) && first(host) == first(name);
    if names.iter().any(|name| name.eq_ignore_ascii_case(host)) {
        Some(Match::Exact)
    } else {
        names.iter().any(short).then_some(Match::Short)
    }
}

/// A machine that said what it calls itself.
struct Named<T> {
    machine: T,
    names: Vec<String>,
    /// The link was pressed in a pane of this one.
    is_the_panes: bool,
}

/// The one machine a link's `host` means. The best match wins, and the pane's own machine among
/// those that match exactly. Two that match equally well are refused, since either could be wrong,
/// and so is a short match while one of `silent`, which did not answer, may be the exact one.
fn the_one_named<T>(host: &str, asked: Vec<Named<T>>, silent: &[String]) -> Result<T, String> {
    let ranked = asked.into_iter().filter_map(|named| {
        let how = matches(host, &named.names)?;
        Some(((how, how == Match::Exact && named.is_the_panes), named.machine))
    });
    let mut best = None;
    let mut is_shared = false;
    for (rank, machine) in ranked {
        match &best {
            Some((held, _)) if *held > rank => {}
            Some((held, _)) if *held == rank => is_shared = true,
            _ => {
                best = Some((rank, machine));
                is_shared = false;
            }
        }
    }
    match best {
        None | Some(((Match::Short, _), _)) if !silent.is_empty() => Err(format!(
            "the link names {host}, and {} did not say whether that is its name",
            silent.join(", ")
        )),
        None => Err(format!("the link names {host}, and no attached machine has that name")),
        Some(_) if is_shared => {
            Err(format!("the link names {host}, and more than one attached machine has that name"))
        }
        Some((_, machine)) => Ok(machine),
    }
}

fn percent_decoded(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let mut digit = || char::from(bytes.next()?).to_digit(16);
            u8::try_from(digit()? * 16 + digit()?).ok()?
        } else {
            byte
        });
    }
    String::from_utf8(decoded).ok()
}

/// A `file://` link's host, which may be empty, and its path.
fn host_and_path(url: &str) -> Result<(String, String), String> {
    let refused = || format!("{url:?} does not name a file");
    let rest = url.strip_prefix("file://").ok_or_else(refused)?;
    let (host, path) = rest.split_at(rest.find('/').ok_or_else(refused)?);
    // A line number or an anchor, which some programs add.
    let path = path.split(['#', '?']).next().unwrap_or_default();
    let path = percent_decoded(path)
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or_else(refused)?;
    Ok((host.to_string(), path))
}

fn machine_named(window: WindowId, host: &str, pane: &DaemonId) -> Result<Machine, String> {
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return Machine::of(pane, session::is_remote(pane));
    }
    let ask = |daemon: &DaemonId| -> Result<Named<Machine>, String> {
        let named = Machine::of(daemon, session::is_remote(daemon)).and_then(|machine| {
            let names = machine.names()?;
            Ok(Named { machine, names, is_the_panes: daemon == pane })
        });
        named.map_err(|why: String| {
            log::info(
                "pane_file.machine_unasked",
                fields! { "daemon" => daemon.to_string(), "why" => why },
            );
            daemon.to_string()
        })
    };
    let (own, others): (Vec<DaemonId>, Vec<DaemonId>) =
        session::attached_daemons(window).into_iter().partition(|daemon| daemon == pane);
    let (mut asked, mut silent) = (Vec::new(), Vec::new());
    for answer in own.iter().map(ask) {
        match answer {
            Ok(named) => asked.push(named),
            Err(daemon) => silent.push(daemon),
        }
    }
    // Most links are to the machine that printed them, and another one can be slow to answer.
    let is_exact = |named: &Named<Machine>| matches(host, &named.names) == Some(Match::Exact);
    if !asked.iter().any(is_exact) {
        std::thread::scope(|scope| {
            let asking: Vec<_> =
                others.iter().map(|daemon| (daemon, scope.spawn(move || ask(daemon)))).collect();
            for (daemon, asking) in asking {
                match asking.join().unwrap_or_else(|_| Err(daemon.to_string())) {
                    Ok(named) => asked.push(named),
                    Err(daemon) => silent.push(daemon),
                }
            }
        });
    }
    the_one_named(host, asked, &silent)
}

fn files_named(
    window: WindowId,
    urls: &[String],
    pane: &DaemonId,
) -> Result<Vec<PaneFile>, String> {
    let links: Vec<(String, String)> =
        urls.iter().map(|url| host_and_path(url)).collect::<Result<_, _>>()?;
    let mut files = Vec::with_capacity(links.len());
    for links in links.chunk_by(|one, next| one.0 == next.0) {
        let paths: Vec<&str> = links.iter().map(|(_, path)| path.as_str()).collect();
        files.extend(machine_named(window, &links[0].0, pane)?.files(&paths)?);
    }
    Ok(files)
}

/// The file that `row` of `pane` stands for, or none. Its machine is asked about it only when the
/// pane's type does not say whether it is a folder, since a person is dragging already.
fn file_of_row(daemon: &DaemonId, pane: &PaneId, row: u32) -> Result<Vec<PaneFile>, String> {
    let row = u16::try_from(row).map_err(|_| format!("a pane has no row {row}"))?;
    let file = session::file_at(daemon, pane, row).unwrap_or_else(|why| {
        log::info(
            "pane_file.row_unknown",
            fields! { "daemon" => daemon.to_string(), "pane" => pane.to_string(), "why" => why },
        );
        None
    });
    let Some(file) = file else { return Ok(Vec::new()) };
    let on = session::attached_as(&file.daemon).ok_or_else(|| {
        let machine = if file.machine.is_empty() { &file.daemon } else { &file.machine };
        format!("{} is on {machine}, which is not attached", file.path)
    })?;
    let machine = Machine::of(&on, session::is_remote(&on))?;
    match file.kind {
        Some(kind @ (FileKind::File | FileKind::Directory)) => {
            Ok(vec![machine.file(&file.path, kind == FileKind::Directory)])
        }
        Some(FileKind::Symlink | FileKind::Other) | None => machine.files(&[&file.path]),
    }
}

pub(crate) fn resolve(window: WindowId, asked: proto::ResolvePaneFiles) -> Response {
    answered_later(session::window_name(window), move || {
        let daemon = DaemonId::new(&asked.daemon_id);
        let found = match asked.row {
            Some(row) => file_of_row(&daemon, &PaneId::new(&asked.pane_id), row),
            None => files_named(window, &asked.urls, &daemon),
        };
        let (files, error) = match found {
            Ok(files) => (files, String::new()),
            Err(why) => (Vec::new(), why),
        };
        event::Payload::PaneFilesResolved(proto::PaneFilesResolved {
            request_id: asked.request_id,
            files,
            error,
        })
    })
}

pub(crate) fn fetch(window: WindowId, asked: proto::FetchPaneFile) -> Response {
    let Some(file) = asked.file else { return Response::failure("no file was named") };
    let window = session::window_name(window);
    let copy = daemon_proto::RunCopy {
        id: Minter::new(Mint::Drawn).pane().to_string(),
        sources: vec![place(&file)],
        target: Some(daemon_proto::run_copy::Target::Into(daemon_proto::CopyPlace {
            path: asked.directory,
            ..daemon_proto::CopyPlace::default()
        })),
    };
    answered_later(window, move || {
        let mut fetched = proto::PaneFileFetched {
            fetch_id: asked.fetch_id,
            ..proto::PaneFileFetched::default()
        };
        match copies::run(copy, drop).map(|paths| paths.into_iter().next()) {
            Ok(Some(path)) => fetched.path = path,
            Ok(None) => fetched.error = "the daemon did not say where the copy is".into(),
            Err(NotCopied::Canceled) => fetched.canceled = true,
            Err(NotCopied::Failed(why)) => fetched.error = why,
        }
        event::Payload::PaneFileFetched(fetched)
    })
}

/// Where a copy reads `file`.
pub(crate) fn place(file: &PaneFile) -> daemon_proto::CopyPlace {
    daemon_proto::CopyPlace {
        machine: file.machine.clone(),
        path: file.path.clone(),
        expected_daemon_socket: (!file.machine.is_empty()).then(|| file.link.clone()),
    }
}

fn answered_later(
    window: String,
    answer: impl FnOnce() -> event::Payload + Send + 'static,
) -> Response {
    let spawned = std::thread::Builder::new()
        .name("pane file".into())
        .spawn(move || ffi::emit(&Event::new(answer()).for_window(&window)));
    match spawned {
        Ok(_) => Response::ok(),
        Err(error) => Response::failure(format!("could not look for the file: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(all: &[&str]) -> Vec<String> {
        all.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_links_host_matches_a_machine_by_its_short_or_full_name() {
        let is_named = |host, all: &[&str]| matches(host, &names(all)).is_some();
        assert!(is_named("devbox", &["devbox.corp.example"]));
        assert!(is_named("DevBox.corp.example", &["devbox.corp.example"]));
        assert!(is_named("devbox.corp.example", &["other", "devbox"]));
        assert!(!is_named("devbox.a", &["devbox.b"]));
        assert!(!is_named("devbox2", &["devbox"]));
        assert!(!is_named("devbox", &[]));
    }

    #[test]
    fn of_several_machines_a_link_means_the_one_whose_name_it_is() {
        let the_one = |host, machines: &[(&'static str, &[&str])]| {
            let asked = machines.iter().enumerate().map(|(index, (machine, all))| Named {
                machine: *machine,
                names: names(all),
                is_the_panes: index == 0,
            });
            the_one_named(host, asked.collect(), &[]).ok()
        };
        let a = ("a", ["build", "build.a.example"].as_slice());
        let b = ("b", ["build.b.example"].as_slice());
        let other = ("other", ["laptop"].as_slice());

        assert_eq!(the_one("build.b.example", &[a, b]), Some("b"), "over the pane's short name");
        assert_eq!(the_one("build.b.example", &[b, a]), Some("b"));
        assert_eq!(the_one("build", &[b, a]), Some("a"), "the exact name");
        assert_eq!(the_one("build", &[other, b]), Some("b"));
        let c = ("c", ["build.c.example"].as_slice());
        assert_eq!(the_one("build", &[b, c]), None, "either could be meant");
        assert_eq!(the_one("build", &[a, ("twin", a.1)]), Some("a"), "the pane's own of two");
        assert_eq!(the_one("build", &[other, a, ("twin", a.1)]), None);
        assert_eq!(the_one("elsewhere", &[a, b]), None);
    }

    #[test]
    fn a_short_name_is_not_enough_while_another_machine_has_not_answered() {
        let the_one = |host, silent: &[String]| {
            let names = names(&["build", "build.a.example"]);
            the_one_named(host, vec![Named { machine: "a", names, is_the_panes: true }], silent)
        };
        let silent = ["devbox".to_string()];
        assert_eq!(the_one("build.b.example", &[]), Ok("a"));
        let refused = the_one("build.b.example", &silent).unwrap_err();
        assert!(refused.contains("devbox"), "{refused}");
        assert_eq!(the_one("build.a.example", &silent), Ok("a"));
    }

    #[test]
    fn a_link_splits_into_its_host_and_its_decoded_path() {
        let split = |url: &str| host_and_path(url).ok();
        let named = |host: &str, path: &str| Some((host.to_string(), path.to_string()));
        assert_eq!(split("file://box/tmp/a%20b%C3%A9.txt"), named("box", "/tmp/a bé.txt"));
        assert_eq!(split("file:///tmp/x"), named("", "/tmp/x"));
        assert_eq!(split("file://box/tmp/a.rs#L12"), named("box", "/tmp/a.rs"));
        assert_eq!(split("file://box/tmp/a%23b"), named("box", "/tmp/a#b"));
        for refused in [
            "file://box/tmp/a%0Ab",
            "file://box/tmp/a%FF",
            "file://box/tmp/a%2",
            "file://box/tmp/a%+1",
            "file://box",
            "https://box/tmp",
        ] {
            assert_eq!(split(refused), None, "{refused}");
        }
    }
}
