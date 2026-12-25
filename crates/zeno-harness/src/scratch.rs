//! The directories tests make under one root, each named for the process that made it.
//!
//! A test process removes its own as it ends. One that was killed cannot, so each test process also
//! looks once for directories whose process has gone, and removes those nothing uses any more.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, Once, PoisonError};
use std::time::{Duration, SystemTime};

/// A socket path must fit `sockaddr_un.sun_path`, 104 bytes on macOS, so the root stays short.
pub(crate) const ROOT: &str = "/tmp/zeno-test";

/// A daemon can outlive its test for a while, so a directory this young is left alone whatever
/// the checks below say of it.
const LEFT_ALONE_FOR: Duration = Duration::from_hours(1);

/// How deep under a test's directory a daemon's socket can be: `home/.zeno/daemon/release.sock`.
const SOCKET_DEPTH: usize = 4;

/// An empty directory of this process's own, `/tmp/zeno-test/<name>-<pid>`, which goes when the
/// process ends. Asking again for the same name empties it.
///
/// `name` is lowercase words joined by hyphens, which is how the directory is known for a test's
/// once this process has gone.
pub fn scratch_home(name: &str) -> PathBuf {
    let path = PathBuf::from(format!("{ROOT}/{name}-{}", std::process::id()));
    assert_eq!(
        path.file_name().and_then(|name| owner_of(name.to_str()?)),
        i32::try_from(std::process::id()).ok(),
        "{name:?} is not lowercase words joined by hyphens, so nothing would clean up after it"
    );
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("the harness root should be writable");
    remove_at_exit(&path);
    sweep_once();
    path
}

/// Copies the program at `binary` to `to`. A build directory can be on another volume, where each
/// copy is a whole one, so on macOS one copy is brought to the root's volume and the rest are clones of
/// that, which take no room.
pub(crate) fn copy_program(binary: &Path, to: &Path) {
    static NEARBY: Mutex<Option<HashMap<PathBuf, PathBuf>>> = Mutex::new(None);
    let from = if cfg!(target_os = "macos") {
        let mut nearby = NEARBY.lock().unwrap_or_else(PoisonError::into_inner);
        let nearby = nearby.get_or_insert_default();
        let next = nearby.len();
        nearby
            .entry(binary.to_path_buf())
            .or_insert_with(|| {
                let directory = PathBuf::from(format!("{ROOT}/programs-{}", std::process::id()));
                std::fs::create_dir_all(&directory).expect("the harness root should be writable");
                remove_at_exit(&directory);
                let copy = directory.join(next.to_string());
                std::fs::copy(binary, &copy).expect("the program can be copied");
                copy
            })
            .clone()
    } else {
        binary.to_path_buf()
    };
    std::fs::copy(from, to).expect("the program can be copied");
}

/// Removes `path` when this process exits. A static is never dropped, and libtest ends its process
/// without unwinding, so an exit handler is what is left.
fn remove_at_exit(path: &Path) {
    static LEFT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    static REGISTERED: Once = Once::new();

    extern "C" fn remove_all() {
        for path in LEFT.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    let mut left = LEFT.lock().unwrap_or_else(PoisonError::into_inner);
    if !left.iter().any(|kept| kept == path) {
        left.push(path.to_path_buf());
    }
    REGISTERED.call_once(|| {
        // SAFETY: the handler touches only a static and the file system, and does not unwind.
        unsafe { libc::atexit(remove_all) };
    });
}

/// Starts the one sweep this process makes, on a thread of its own so that no test waits for it.
/// A process that ends first leaves the rest to the next.
pub(crate) fn sweep_once() {
    static SWEPT: Once = Once::new();
    SWEPT.call_once(|| {
        std::thread::spawn(|| {
            for root in [PathBuf::from(ROOT), std::env::temp_dir().join("zeno-test")] {
                sweep(&root, LEFT_ALONE_FOR, open_files);
            }
        });
    });
}

/// Removes the directories in `root` whose process has gone, which are older than `young`, have no
/// socket that answers and hold no file in `open_files`. That is asked only when there is something
/// to remove, and `None` from it removes nothing.
fn sweep(root: &Path, young: Duration, open_files: impl FnOnce() -> Option<String>) {
    let abandoned: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| entry.file_name().to_str().and_then(owner_of).is_some_and(has_gone))
        .filter(|entry| {
            let changed = entry.metadata().and_then(|metadata| metadata.modified());
            changed
                .is_ok_and(|at| SystemTime::now().duration_since(at).is_ok_and(|age| age > young))
        })
        .map(|entry| entry.path())
        .collect();
    if abandoned.is_empty() {
        return;
    }
    let Some(open) = open_files() else { return };
    for path in abandoned {
        let within = format!("{}/", path.display());
        let itself = path.display().to_string();
        // Matched anywhere in the line, since /tmp is a link to /private/tmp and lsof names the latter.
        let used = open.lines().any(|line| line.contains(&within) || line.ends_with(&itself));
        if !used && !answers(&path, SOCKET_DEPTH) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// The process a directory here was made by, from its name: `older-daemon-123`, or `d123-4` and
/// `r123-install` for the many that one process makes. `None` for any other name.
fn owner_of(name: &str) -> Option<i32> {
    let pid = |digits: &str| {
        let whole = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
        whole.then(|| digits.parse().ok()).flatten().filter(|pid| *pid > 0)
    };
    let mut letters = name.chars();
    if letters.next().is_some_and(|first| first.is_ascii_lowercase())
        && let Some((digits, _)) = letters.as_str().split_once('-')
        && let Some(pid) = pid(digits)
    {
        return Some(pid);
    }
    let (words, digits) = name.rsplit_once('-')?;
    let is_words = words
        .split('-')
        .all(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_lowercase()));
    is_words.then(|| pid(digits)).flatten()
}

fn has_gone(pid: i32) -> bool {
    // SAFETY: signal 0 asks whether the process is there and sends nothing.
    let asked = unsafe { libc::kill(pid, 0) };
    asked == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Whether something accepts on a socket under `directory`.
fn answers(directory: &Path, depth: usize) -> bool {
    std::fs::read_dir(directory).into_iter().flatten().flatten().any(|entry| {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => depth > 0 && answers(&path, depth - 1),
            Ok(_) if path.extension().is_some_and(|extension| extension == "sock") => {
                UnixStream::connect(path).is_ok()
            }
            _ => false,
        }
    })
}

/// Every file, directory and socket this user's processes have open, a line each, or `None` when
/// `lsof` cannot say, as on a machine without it.
fn open_files() -> Option<String> {
    // SAFETY: getuid only reads who is running this.
    let user = unsafe { libc::getuid() }.to_string();
    let listed = Command::new("lsof")
        .args(["-w", "-n", "-P", "-u", &user, "-Fn"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    // It exits 1 over a process it may not read, having listed the rest, so what it printed counts.
    (!listed.stdout.is_empty()).then(|| String::from_utf8_lossy(&listed.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    const YOUNG: Duration = Duration::from_mins(1);

    /// The pid of a process that has run and gone.
    fn a_gone_process() -> u32 {
        let mut child = Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        child.id()
    }

    fn old(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(path.join("home")).unwrap();
        age(&path);
        path
    }

    fn age(path: &Path) {
        let then = SystemTime::now() - YOUNG * 2;
        std::fs::File::open(path).unwrap().set_modified(then).unwrap();
    }

    #[test]
    fn what_a_gone_process_left_is_swept() {
        let root = scratch_home("sweep-gone");
        let gone = a_gone_process();
        let left =
            [format!("d{gone}-4"), format!("r{gone}-install"), format!("older-daemon-{gone}")];
        let left = left.map(|name| old(&root, &name));

        sweep(&root, YOUNG, || Some(String::new()));

        for path in left {
            assert!(!path.exists(), "{} was left", path.display());
        }
    }

    #[test]
    fn what_may_still_be_used_is_kept() {
        let root = scratch_home("sweep-kept");
        let gone = a_gone_process();
        let running = old(&root, &format!("older-daemon-{}", std::process::id()));
        let somebody_elses = old(&root, "adapter-guide");
        let young = root.join(format!("named-daemon-{gone}"));
        std::fs::create_dir(&young).unwrap();
        let answering = old(&root, &format!("d{gone}-1"));
        let _listener = UnixListener::bind(answering.join("home/daemon.sock")).unwrap();
        let open = old(&root, &format!("d{gone}-2"));
        let working_in = old(&root, &format!("d{gone}-3"));
        // Its name starts like the one before it, and nothing has it open.
        let unused = old(&root, &format!("d{gone}-33"));

        let listed = format!(
            "p1\nn/private{}/home/log\nn/private{}\n",
            open.display(),
            working_in.display()
        );
        sweep(&root, YOUNG, || Some(listed));

        for path in [running, somebody_elses, young, answering, open, working_in] {
            assert!(path.exists(), "{} was removed", path.display());
        }
        assert!(!unused.exists());
    }

    #[test]
    fn nothing_is_swept_when_the_open_files_cannot_be_listed() {
        let root = scratch_home("sweep-unknown");
        let left = old(&root, &format!("d{}-1", a_gone_process()));

        sweep(&root, YOUNG, || None);

        assert!(left.exists());
    }

    /// What `sweep` is given in earnest names a directory something works in.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_directory_a_process_works_in_is_listed_as_open() {
        let home = scratch_home("sweep-listed");
        let mut child = Command::new("sleep").arg("60").current_dir(&home).spawn().unwrap();
        let listed = open_files().expect("macOS has lsof");
        child.kill().unwrap();
        child.wait().unwrap();

        assert!(listed.lines().any(|line| line.ends_with(&home.display().to_string())));
    }

    #[test]
    fn only_names_the_harness_gives_out_have_an_owner() {
        for (name, owner) in [
            ("d12-3", Some(12)),
            ("r12-lock-retry", Some(12)),
            ("older-daemon-12", Some(12)),
            ("adapter-guide", None),
            ("d-12x", None),
            ("Older-12", None),
            ("-12", None),
            ("older-daemon-0", None),
        ] {
            assert_eq!(owner_of(name), owner, "{name}");
        }
    }
}
