//! Copying a file or a folder between two machines, either of which can be this one.
//!
//! `tar` at the source writes to `tar` at the target, and every byte passes through this process,
//! which is how two SSH machines that cannot reach each other can copy, and how a copy knows its
//! progress. Both ends run the same shell scripts, over SSH or not, so a machine needs `sh`,
//! `tar`, `find` and `awk` and nothing of Zeno's.
//!
//! **A copy has its real name only once it is whole.** The target unpacks into a private
//! directory beside where the copy goes, compares it with what the source said it was sending,
//! and only then moves it into place. The last [`HELD_BACK`] bytes are sent once the source has
//! ended well. A copy that is canceled, or whose source fails or whose connection goes, is
//! therefore short, and the target throws it away by itself.

use std::io::{BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::Remote;
use crate::remote::{quoted, silence_sigpipe};

/// More than the padding `tar` ends with, so that what is held back always includes part of the
/// last file, or its whole entry.
const HELD_BACK: usize = 64 << 10;

/// The most an archive holds for each entry beyond the entry's own bytes, long names and dates
/// included.
const ENTRY_OVERHEAD: u64 = 16 << 10;

/// How long a canceled copy's processes have to clean up before they are killed.
const ENDS_WITHIN: Duration = Duration::from_secs(2);

/// Printed before a script's own output, since a login script may print something first.
const BEGINS: &str = "zeno-copy-begins:";

/// A machine that a copy reads from or writes to.
#[derive(Debug, Clone)]
pub enum End {
    Here,
    There {
        /// What the machine is called to the person.
        name: String,
        remote: Remote,
    },
}

impl End {
    /// Runs a script to its end and returns what it printed. Paths in the script need
    /// [`quoted`].
    pub fn shell(&self, script: &str, watch: &Watch) -> Result<String, Failure> {
        let mut running = Running::start(self, script, Stdio::null(), watch)?;
        let mut said = Vec::new();
        let _ = running.output().and_then(|mut output| output.read_to_end(&mut said));
        let status = running.wait().map_err(Failure::Failed)?;
        if watch.is_canceled() {
            Err(Failure::Canceled)
        } else if status.success() {
            Ok(String::from_utf8_lossy(&said).into_owned())
        } else {
            Err(Failure::Failed(running.reason(status)))
        }
    }

    fn command(&self, script: &str) -> Command {
        let script = format!("printf %s {BEGINS}\n{script}");
        match self {
            End::Here => {
                let mut command = crate::sealed_command("/bin/sh");
                command.args(["-c", &script]);
                command
            }
            End::There { remote, .. } => {
                let mut command = remote.command();
                command.args(["sh", "-c", &quoted(&script)]);
                command
            }
        }
    }
}

/// What a source holds. The target has to hold the same before the copy gets its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measured {
    pub folder: bool,
    /// The contents of every regular file, together.
    pub bytes: u64,
    /// Every file, folder and link, the folder itself included. 1 for a file.
    pub entries: u64,
    /// Its permission bits.
    pub mode: u32,
}

/// Where a copy goes.
#[derive(Debug, Clone, Copy)]
pub enum Target<'a> {
    /// Into this directory under the source's own name, or `name 2`, `name 3` and so on when
    /// that is taken. Nothing there is ever replaced.
    Into(&'a str),
    /// At this path, replacing a file that is there. For a file only.
    Replacing(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Nothing was left at the target.
    Canceled,
    /// Nothing was left at the target.
    Failed(String),
    /// Everything was sent and no answer came back, so the copy may be there.
    Unknown(String),
}

/// How a copy is going, and the way to end it from another thread.
#[derive(Debug, Default)]
pub struct Watch {
    moved_bytes: AtomicU64,
    sending: AtomicBool,
    canceled: AtomicBool,
    running: Mutex<Vec<libc::pid_t>>,
}

impl Watch {
    /// What has been sent so far. Slightly more than the files hold by the end, since names and
    /// padding count too.
    pub fn moved_bytes(&self) -> u64 {
        self.moved_bytes.load(Ordering::Relaxed)
    }

    /// Whether bytes are being sent now, rather than counted before or checked after.
    pub fn is_sending(&self) -> bool {
        self.sending.load(Ordering::Relaxed)
    }

    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        let running = self.running();
        self.canceled.store(true, Ordering::Release);
        for group in running.iter() {
            signal(*group, libc::SIGTERM);
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, Vec<libc::pid_t>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn signal(group: libc::pid_t, signal: libc::c_int) {
    // SAFETY: kill takes two integers. The group is one this process started and has not reaped.
    unsafe { libc::kill(-group, signal) };
}

/// A child starts with the signals its parent blocks blocked too, and one that blocks SIGTERM
/// could not be canceled.
fn end_on_signals(command: &mut Command) {
    // SAFETY: the closure runs between fork and exec, where sigemptyset and sigprocmask may be
    // called, and touches only its own set.
    unsafe {
        command.pre_exec(|| {
            let mut none = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(none.as_mut_ptr());
            if libc::sigprocmask(libc::SIG_SETMASK, none.as_ptr(), std::ptr::null_mut()) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// One end of a copy, in a process group of its own so that ending it ends its `tar` too.
struct Running<'a> {
    child: Child,
    group: libc::pid_t,
    errors: Option<JoinHandle<String>>,
    /// The machine it runs on, when that is not this one.
    machine: Option<String>,
    watch: &'a Watch,
}

impl<'a> Running<'a> {
    fn start(end: &End, script: &str, input: Stdio, watch: &'a Watch) -> Result<Self, Failure> {
        let mut command = end.command(script);
        command.stdin(input).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        end_on_signals(&mut command);
        let mut running = watch.running();
        if watch.is_canceled() {
            return Err(Failure::Canceled);
        }
        let mut child = command
            .spawn()
            .map_err(|error| Failure::Failed(format!("could not start copying: {error}")))?;
        let group = libc::pid_t::try_from(child.id()).expect("a pid fits");
        running.push(group);
        drop(running);
        let errors = child.stderr.take().map(|mut pipe| {
            thread::spawn(move || {
                let mut text = Vec::new();
                let _ = pipe.read_to_end(&mut text);
                String::from_utf8_lossy(&text).into_owned()
            })
        });
        let machine = match end {
            End::Here => None,
            End::There { name, .. } => Some(name.clone()),
        };
        Ok(Running { child, group, errors, machine, watch })
    }

    /// What the script prints. Fails if it ended before it began.
    fn output(&mut self) -> std::io::Result<BufReader<ChildStdout>> {
        let mut output = BufReader::new(self.child.stdout.take().expect("the output is piped"));
        let mut last = Vec::with_capacity(BEGINS.len() + 1);
        while last != BEGINS.as_bytes() {
            let mut byte = [0];
            output.read_exact(&mut byte)?;
            last.push(byte[0]);
            if last.len() > BEGINS.len() {
                last.remove(0);
            }
        }
        Ok(output)
    }

    fn input(&mut self) -> ChildStdin {
        self.child.stdin.take().expect("the input is piped")
    }

    /// Reaped only with the watch locked, so that a cancel never signals a group whose id has
    /// been given to another.
    fn wait(&mut self) -> Result<ExitStatus, String> {
        let mut canceled_at = None;
        loop {
            {
                let mut running = self.watch.running();
                if let Some(status) = self.child.try_wait().map_err(|error| error.to_string())? {
                    running.retain(|group| *group != self.group);
                    return Ok(status);
                }
                if self.watch.is_canceled()
                    && canceled_at.get_or_insert_with(Instant::now).elapsed() > ENDS_WITHIN
                {
                    signal(self.group, libc::SIGKILL);
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the connection is what failed: ssh ends with 255 then, and with no code when it is
    /// killed.
    fn lost_connection(&self, status: ExitStatus) -> bool {
        self.machine.is_some() && matches!(status.code(), None | Some(255))
    }

    /// Why it failed, in its own words.
    fn reason(&mut self, status: ExitStatus) -> String {
        let said = self.errors.take().and_then(|errors| errors.join().ok()).unwrap_or_default();
        let said = last_words(&said);
        match &self.machine {
            Some(machine) if self.lost_connection(status) => {
                let lost = format!("the SSH connection to {machine} was lost");
                said.map_or(lost.clone(), |said| format!("{lost}: {said}"))
            }
            _ => said.map_or_else(|| format!("it ended with {status}"), str::to_string),
        }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut running = self.watch.running();
        if running.contains(&self.group) {
            running.retain(|group| *group != self.group);
            signal(self.group, libc::SIGTERM);
            drop(running);
            let _ = self.child.wait();
        }
    }
}

/// The last thing it said, less what `tar` ends with after naming the problem, and the `(null)`
/// macOS's prints for a file it may not read.
fn last_words(said: &str) -> Option<&str> {
    said.lines().map(str::trim).rfind(|line| {
        !line.is_empty() && !line.contains("previous errors") && !line.ends_with("(null)")
    })
}

/// What both ends' scripts begin with. macOS's own `tar` is named because another one may not
/// know its options, and without them it writes a file's extended attributes as a second file
/// called `._name`, and a file with holes in a form only some can read. It also needs a UTF-8
/// locale to read a name that is not ASCII. GNU `tar` takes a backslash in a name it is given for an
/// escape unless told otherwise.
///
/// Every `cd` is `cd -P`. Without it the shell takes `link/..` for the folder the link is in, where
/// every other program goes to the one above what the link points at.
const PRELUDE: &str = r#"
fail() { printf '%s\n' "$1" >&2; exit 1; }
pack=
if [ "$(uname)" = Darwin ]; then
  tar() { /usr/bin/tar "$@"; }
  export COPYFILE_DISABLE=1 LC_ALL=en_US.UTF-8
  pack='--no-mac-metadata --no-xattrs --no-acls --no-fflags --no-read-sparse'
else
  case "$(tar --version 2>/dev/null)" in *GNU*) pack=--no-unquote ;; esac
fi
tree() {
  ( cd -P -- "$1" || exit 1
    bytes=$({ find . -type f -exec wc -c {} + || echo unreadable; } |
      awk '$0 == "unreadable" { bad = 1; exit 1 }
        !(NF == 2 && $2 == "total") { all += $1 }
        END { if (bad) exit 1; printf "%.0f", all }') || exit 1
    printf '%s %s\n' "$bytes" "$(($(find . | wc -l)))" )
}
"#;

/// What each of `paths` holds, in their order. Fails on the first that is missing, or that is
/// or has in it something other than files, folders and links. A link given as a path is
/// followed, and one inside a folder is copied as a link.
pub fn measure(end: &End, paths: &[String], watch: &Watch) -> Result<Vec<Measured>, Failure> {
    let mut script = PRELUDE.to_string();
    script.push_str(
        r#"
measure() {
  mode=$(ls -dlL -- "$1" 2>/dev/null | cut -c 2-10)
  if [ -d "$1" ]; then
    other=$(cd -P -- "$1" && find . ! -type f ! -type d ! -type l | head -n 1) ||
      fail "$1 cannot be read"
    [ -z "$other" ] || fail "$1/${other#./} is not a file, a folder or a link"
    held=$(tree "$1") || exit 1
    printf 'folder %s %s\n' "$held" "$mode"
  elif [ -f "$1" ]; then
    [ -r "$1" ] || fail "$1 cannot be read"
    printf 'file %s 1 %s\n' "$(($(wc -c < "$1")))" "$mode"
  elif [ -e "$1" ]; then
    fail "$1 is not a file or a folder"
  else
    fail "$1 does not exist"
  fi
}
"#,
    );
    for path in paths {
        script.push_str("measure ");
        script.push_str(&quoted(path));
        script.push('\n');
    }
    let said = end.shell(&script, watch)?;
    let measured: Option<Vec<Measured>> = said
        .lines()
        .map(|line| {
            let mut words = line.split(' ');
            let folder = words.next()? == "folder";
            let bytes = words.next()?.parse().ok()?;
            let entries = words.next()?.parse().ok()?;
            Some(Measured { folder, bytes, entries, mode: mode_bits(words.next()?)? })
        })
        .collect();
    measured.filter(|measured| measured.len() == paths.len()).ok_or_else(|| {
        Failure::Failed(format!("the size of what to copy could not be read: {said:?}"))
    })
}

/// `rwxr-x---`, as `ls` prints it, as bits.
fn mode_bits(letters: &str) -> Option<u32> {
    (letters.len() == 9).then(|| {
        letters
            .bytes()
            .fold(0, |bits, letter| bits << 1 | u32::from(!matches!(letter, b'-' | b'S' | b'T')))
    })
}

/// Copies `path` on `from`, which [`measure`] found to hold `measured`, to `target` on `to`, and
/// returns the copy's path. `id` is one word that no other copy to the same directory uses.
pub fn copy(
    from: &End,
    path: &str,
    measured: Measured,
    to: &End,
    target: Target<'_>,
    id: &str,
    watch: &Watch,
) -> Result<String, Failure> {
    // A link to a folder often ends in a slash.
    let path = if measured.folder { path.trim_end_matches('/') } else { path };
    let (directory, name) = match target {
        Target::Into(directory) => (directory, split(path)?.1),
        Target::Replacing(_) if measured.folder => {
            return Err(Failure::Failed(format!("{path} is a folder, not a file")));
        }
        Target::Replacing(at) => split(at)?,
    };
    let mut receiving = Running::start(
        to,
        &unpacking(directory, name, target, measured, id),
        Stdio::piped(),
        watch,
    )?;
    let mut sending = Running::start(from, &packing(path, measured)?, Stdio::null(), watch)?;
    watch.sending.store(true, Ordering::Relaxed);
    // Before anything is sent: a login script can print more than the pipes hold, and until that is
    // read the target does not get to reading the copy.
    let answers = receiving.output();
    let input = receiving.input();
    silence_sigpipe(&input);

    let most = (measured.bytes + (measured.entries + 64) * ENTRY_OVERHEAD)
        .saturating_add(watch.moved_bytes());
    let mut feed = Feed { input: Some(input), held: Vec::new(), most, watch };
    // A source that ended before it began has sent nothing, and says why when it is waited for.
    let read_to_end = if answers.is_err() {
        Err(std::io::ErrorKind::BrokenPipe.into())
    } else {
        sending.output().map_or(Ok(()), |mut output| feed.all_but_the_end(&mut output))
    };
    let sent = match read_to_end {
        // Without this, a folder copied into itself would go on until the disk is full.
        Err(_) if feed.is_over() => {
            return Err(Failure::Failed(
                "it grew while it was copied, or it holds the place it was copied to".into(),
            ));
        }
        // The target ended first, and says why below.
        Err(_) => None,
        Ok(()) => Some(sending.wait().map_err(Failure::Failed)?),
    };
    if watch.is_canceled() {
        return Err(Failure::Canceled);
    }
    let mut complete = false;
    match sent {
        Some(status) if status.success() => complete = feed.the_end().is_ok(),
        Some(status) => return Err(Failure::Failed(sending.reason(status))),
        None => {}
    }
    drop(feed);
    watch.sending.store(false, Ordering::Relaxed);

    let mut answer = String::new();
    let _ = answers.and_then(|mut output| output.read_to_string(&mut answer));
    let status = receiving.wait().map_err(Failure::Failed)?;
    if let Some(name) = answer.strip_prefix("placed ").and_then(|rest| rest.strip_suffix('\n')) {
        return Ok(joined(directory, name));
    }
    let unanswered = receiving.lost_connection(status) || status.success();
    let reason = receiving.reason(status);
    if complete && unanswered {
        Err(Failure::Unknown(reason))
    } else if watch.is_canceled() {
        Err(Failure::Canceled)
    } else {
        Err(Failure::Failed(reason))
    }
}

/// What goes to the target, less its last [`HELD_BACK`] bytes until [`Feed::the_end`].
struct Feed<'a> {
    input: Option<ChildStdin>,
    held: Vec<u8>,
    /// Where the watch's count stands once more has come than the source can hold.
    most: u64,
    watch: &'a Watch,
}

impl Feed<'_> {
    fn is_over(&self) -> bool {
        self.watch.moved_bytes() + self.held.len() as u64 > self.most
    }

    fn all_but_the_end(&mut self, from: &mut impl Read) -> std::io::Result<()> {
        let mut chunk = vec![0; HELD_BACK];
        loop {
            let read = match from.read(&mut chunk) {
                Ok(0) => return Ok(()),
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            self.held.extend_from_slice(&chunk[..read]);
            if self.is_over() {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            let ready = self.held.len().saturating_sub(HELD_BACK);
            self.send(ready)?;
        }
    }

    fn the_end(&mut self) -> std::io::Result<()> {
        self.send(self.held.len())
    }

    fn send(&mut self, bytes: usize) -> std::io::Result<()> {
        if let Some(input) = &mut self.input {
            input.write_all(&self.held[..bytes])?;
        }
        self.held.drain(..bytes);
        self.watch.moved_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        Ok(())
    }
}

fn packing(path: &str, measured: Measured) -> Result<String, Failure> {
    Ok(if measured.folder {
        format!("{PRELUDE}\ncd -P -- {} && tar $pack -cf - .\n", quoted(path))
    } else {
        let (directory, name) = split(path)?;
        // A link to a file is followed, and `./` keeps a name from being read as an option.
        let name = quoted(&format!("./{name}"));
        format!("{PRELUDE}\ncd -P -- {} && tar $pack -chf - {name}\n", quoted(directory))
    })
}

/// A signal can come at any time, also when the script has just begun to clean up. So the folder is
/// made while signals are ignored, and a signal cleans up by itself rather than only ending the
/// script: a shell that is ended within what it does at its end does no more of it.
fn unpacking(
    directory: &str,
    name: &str,
    target: Target<'_>,
    measured: Measured,
    id: &str,
) -> String {
    let Measured { folder, bytes, entries, mode } = measured;
    let (stem, extension) = numbered_parts(name, folder);
    // `zeno cp` gives a file the time it was copied, as `cp` does. A dropped one keeps its own,
    // as in the Finder.
    let touch = if matches!(target, Target::Replacing(_)) { "-m" } else { "" };
    let place = match target {
        Target::Into(_) => INTO,
        Target::Replacing(_) => REPLACING,
    };
    format!(
        "{PRELUDE}
directory={directory}
staged=$directory/{staged}
stem={stem}
extension={extension}
mode=$(printf %o \"$((0{mode:o} & ~0$(umask)))\")
item=
clean() {{
  trap '' HUP INT TERM PIPE
  find \"$staged\" -type d -exec chmod u+rwx {{}} \\; 2>/dev/null
  rm -rf -- \"$staged\"
}}
[ -d \"$directory\" ] || fail \"there is no folder $directory\"
trap '' HUP INT TERM PIPE
mkdir -m 700 -- \"$staged\" || exit 1
trap clean EXIT
trap 'clean; exit 1' HUP INT TERM PIPE
mkdir \"$staged/in\" \"$staged/out\" || exit 1
( cd -P -- \"$staged/in\" && tar -x {touch} -o -f - ) || exit 1
cat > /dev/null
if {folder}; then
  item=$staged/in
  arrived=$(tree \"$item\") || exit 1
else
  for found in \"$staged/in\"/* \"$staged/in\"/.[!.]* \"$staged/in\"/..?*; do
    [ -f \"$found\" ] && item=$found
  done
  [ -n \"$item\" ] || fail 'the file did not arrive'
  arrived=\"$(($(wc -c < \"$item\"))) 1\"
fi
[ \"$arrived\" = '{bytes} {entries}' ] ||
  fail \"what arrived is not what was sent: ${{arrived% *}} of {bytes} bytes, ${{arrived#* }} of \\
{entries} entries. It may have changed while it was copied\"
trap '' HUP INT TERM PIPE
{place}",
        directory = quoted(directory),
        staged = quoted(&format!(".zeno-copy-{id}")),
        stem = quoted(stem),
        extension = quoted(extension),
    )
}

/// Moves the copy to the first free name. A hard link is what cannot replace a file that somebody
/// makes in the same moment; a folder, and a volume without links, get `mv -n`. Both are given the
/// directory with its slash, never the new path: they would put the copy inside a folder that
/// appeared there.
///
/// A folder's mode is set here because macOS's `tar` leaves it out for the folder it is run in. One
/// that its owner may not write has to be writable to be moved. It gets its mode afterwards, from
/// inside it rather than by its name: BusyBox's `mv -n` can put a folder in place of an empty one
/// that arrived in the same moment.
const INTO: &str = r#"
taken() { [ -e "$1" ] || [ -L "$1" ]; }
closed=
if [ -d "$item" ] && ! { chmod "$mode" "$item" && [ -w "$item" ]; }; then
  closed=yes
  chmod u+rwx "$item"
  cd -P -- "$item" || exit 1
fi
number=1
while [ "$number" -le 10000 ]; do
  name=$stem$extension
  [ "$number" -eq 1 ] || name="$stem $number$extension"
  number=$((number + 1))
  taken "$directory/$name" && continue
  mv -- "$item" "$staged/out/$name" || exit 1
  item=$staged/out/$name
  if [ -d "$item" ] || ! ln -- "$item" "$directory/" 2>/dev/null; then
    said=$(mv -n -- "$item" "$directory/" 2>&1)
    if taken "$item"; then
      taken "$directory/$name" && continue
      fail "$said"
    fi
  fi
  [ -z "$closed" ] || chmod "$mode" . 2>/dev/null
  printf 'placed %s\n' "$name"
  exit 0
done
fail 'every name for the copy is taken'
"#;

const REPLACING: &str = r#"
name=$stem$extension
[ ! -d "$directory/$name" ] || fail "$directory/$name is a folder"
mv -- "$item" "$staged/out/$name" && mv -f -- "$staged/out/$name" "$directory/" || exit 1
printf 'placed %s\n' "$name"
"#;

/// Where a number goes in a name that is taken: `notes 2.txt`, `a.folder 2`, `.env 2`.
fn numbered_parts(name: &str, folder: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && !folder => name.split_at(dot),
        _ => (name, ""),
    }
}

/// An absolute path's directory and last name.
fn split(path: &str) -> Result<(&str, &str), Failure> {
    let refused = || Failure::Failed(format!("{path:?} does not name a file or a folder"));
    let (directory, name) = path.rsplit_once('/').ok_or_else(refused)?;
    if !path.starts_with('/')
        || matches!(name, "" | "." | "..")
        || path.chars().any(char::is_control)
    {
        return Err(refused());
    }
    Ok((if directory.is_empty() { "/" } else { directory }, name))
}

fn joined(directory: &str, name: &str) -> String {
    format!("{}/{name}", directory.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_canceled_as_it_is_placed_still_says_that_it_was() {
        let scratch = std::env::temp_dir().join(format!("zeno-placing-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        for name in ["new", "old"] {
            std::fs::write(scratch.join(name), name).unwrap();
        }
        let path = |name: &str| scratch.join(name).to_str().unwrap().to_string();
        let measured = Measured { folder: false, bytes: 3, entries: 1, mode: 0o644 };
        let old = path("old");
        let target = Target::Replacing(&old);
        let placing = unpacking(scratch.to_str().unwrap(), "old", target, measured, "x");
        // The signal comes from the script's own `mv`, once the file has been moved.
        let script = format!(
            "mv() {{ command mv \"$@\" && sh -c 'kill -TERM $PPID'; }}\n( {} ) | ( {placing} )",
            packing(&path("new"), measured).unwrap(),
        );
        let said = End::Here.shell(&script, &Watch::default());
        let contents = std::fs::read_to_string(&old).unwrap();
        let left = std::fs::read_dir(&scratch).unwrap().count();
        std::fs::remove_dir_all(&scratch).unwrap();
        assert_eq!((said, contents.as_str(), left), (Ok("placed old\n".into()), "new", 2));
    }
}
