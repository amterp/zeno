//! Which app macOS charges a process's permission requests to, and taking that charge on.
//!
//! A process inherits the app that answers for it when it is started, and keeps it for life. A
//! daemon started by the daemon it replaces therefore inherits the first one's app, which an
//! update may have moved, renamed or deleted. macOS may then refuse such a process what was granted
//! to Zeno (`docs/observations/macos-27.2.1.md`).
//!
//! macOS publishes none of these calls, so each is looked up as it is needed: on a macOS without
//! them, and on Linux, every question here goes unanswered and nothing is restarted.

use std::ffi::{CString, OsStr, OsString, c_char};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::launch::{Route, route};

/// The executable of the app `pid` is charged to, as macOS recorded it when that app started:
/// nothing may be there now, or another build. macOS judges the file that was there then, wherever
/// it is now, and lets only Apple's own programs find out where. `None` when macOS does not say.
pub fn charged_to(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return macos::charged_to(pid);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}

/// The executable of the app `pid` is charged to, when no file is there any more.
pub fn app_gone(pid: u32) -> Option<PathBuf> {
    charged_to(pid).filter(|app| is_gone(app))
}

/// The app bundle `executable` is in, which is what a person would look for, or `executable`
/// itself when it is in none.
pub fn bundle_of(executable: &Path) -> &Path {
    executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .unwrap_or(executable)
}

/// Whether `path` names nothing. A path that cannot be looked at, as on a volume that is not
/// answering, is not known to be gone.
fn is_gone(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// The daemon inside the helper application a bundle carries, under the bundle's `Contents`.
const HELPER: &str = "Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon";

/// The same daemon as an executable of the bundle's own, under its `Contents`: what the helper
/// becomes, so that macOS judges its panes as Zeno. Not named `zeno-daemon`, which the app and the
/// CLI take for a build's daemon when they find one beside them.
const MAIN: &str = "MacOS/zeno-daemon-main";

/// The [`MAIN`] of the bundle whose [`HELPER`] is `executable`, whether or not the bundle has one.
pub fn main_of(executable: &Path) -> Option<PathBuf> {
    Some(contents_around(executable, HELPER)?.join(MAIN))
}

/// The [`HELPER`] of the bundle whose [`MAIN`] is `executable`, and any other executable itself.
fn helper_of(executable: &Path) -> PathBuf {
    contents_around(executable, MAIN)
        .map_or_else(|| executable.to_path_buf(), |contents| contents.join(HELPER))
}

/// The `Contents` that `executable` is at `inside` of.
fn contents_around<'a>(executable: &'a Path, inside: &str) -> Option<&'a Path> {
    let contents = executable.ancestors().nth(Path::new(inside).components().count())?;
    (contents.ends_with("Contents") && executable.ends_with(inside)).then_some(contents)
}

/// Where this daemon is found, by whoever is to run it again or looks for what ships beside it:
/// the helper, for a daemon that has become its bundle's [`MAIN`]. Every version of Zeno has a
/// daemon at that path, so a pane that remembers it outlives an update and a rollback.
pub fn daemon_executable() -> io::Result<PathBuf> {
    std::env::current_exe().map(|executable| helper_of(&executable))
}

/// The program this process is to be, for macOS to charge it to its own app: its bundle's [`MAIN`]
/// for the helper of a bundle that has one, and otherwise its own executable. `None` outside an
/// app.
pub fn own_app() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    main_of(&executable)
        .filter(|main| main.is_file())
        .or_else(|| matches!(route(&executable), Route::Open { .. }).then_some(executable))
}

/// Replaces this process with `program`, given `arguments`, charged to the app `program` is in.
/// The pid, the parent, the environment and every descriptor without close-on-exec stay. Returns
/// only when that failed.
pub fn become_own_app(program: &Path, arguments: &[OsString]) -> io::Error {
    match AsOwn::prepare(program, arguments, std::env::vars_os()) {
        Ok(again) => again.exec(),
        Err(error) => error,
    }
}

/// A program ready to replace the process that runs [`AsOwn::exec`], charged to its own app.
///
/// Prepared apart from being run, so that it can be run between fork and exec, where nothing may
/// allocate.
#[derive(Debug)]
pub struct AsOwn {
    program: CString,
    /// Null-terminated, and pointing into the strings after them.
    argv: Vec<*mut c_char>,
    envp: Vec<*mut c_char>,
    _strings: Vec<CString>,
    #[cfg(target_os = "macos")]
    attributes: macos::Attributes,
}

// SAFETY: the pointers are into strings this value owns and never changes, so any thread may
// hold or read them.
unsafe impl Send for AsOwn {}
// SAFETY: as above.
unsafe impl Sync for AsOwn {}

impl AsOwn {
    pub fn prepare(
        program: &Path,
        arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
        environment: impl IntoIterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>,
    ) -> io::Result<AsOwn> {
        let program = CString::new(program.as_os_str().as_bytes())?;
        let mut strings = vec![program.clone()];
        for argument in arguments {
            strings.push(CString::new(argument.as_ref().as_bytes())?);
        }
        let argc = strings.len();
        for (name, value) in environment {
            let mut pair = name.as_ref().to_os_string();
            pair.push("=");
            pair.push(value);
            strings.push(CString::new(pair.as_bytes())?);
        }
        let pointers = |strings: &[CString]| {
            let mut pointers: Vec<_> =
                strings.iter().map(|string| string.as_ptr().cast_mut()).collect();
            pointers.push(std::ptr::null_mut());
            pointers
        };
        Ok(AsOwn {
            program,
            argv: pointers(&strings[..argc]),
            envp: pointers(&strings[argc..]),
            _strings: strings,
            #[cfg(target_os = "macos")]
            attributes: macos::Attributes::in_place_and_disclaimed()?,
        })
    }

    /// Becomes the program. Returns only when that failed, and allocates nothing.
    pub fn exec(&self) -> io::Error {
        #[cfg(target_os = "macos")]
        return self.attributes.exec(&self.program, &self.argv, &self.envp);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (&self.program, &self.argv, &self.envp);
            io::Error::from(io::ErrorKind::Unsupported)
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{CString, OsStr, OsStrExt, PathBuf, c_char, io};
    use std::ffi::{CStr, c_int, c_void};

    /// `struct proc_uniqidentifierinfo` (`sys/proc_info.h`, where the kernel keeps it private).
    #[repr(C)]
    #[derive(Default)]
    struct UniqueIdentifiers {
        uuid: [u8; 16],
        unique: u64,
        parent_unique: u64,
        version: i32,
        original_parent_version: i32,
        reserved: [u64; 2],
    }

    const PROC_PIDUNIQIDENTIFIERINFO: c_int = 17;

    /// `audit_token_t`. The attribution call reads only these two of its eight words.
    type AuditToken = [u32; 8];
    const TOKEN_PID: usize = 5;
    const TOKEN_PID_VERSION: usize = 7;

    type Identity = *mut c_void;
    type Attribution = unsafe extern "C" fn(*const AuditToken, u32) -> Identity;
    type BinaryPath = unsafe extern "C" fn(Identity) -> *const c_char;
    type Release = unsafe extern "C" fn(Identity);
    type SetDisclaim = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, c_int) -> c_int;

    fn symbol(name: &CStr) -> Option<*mut c_void> {
        // SAFETY: dlsym takes a null-terminated name and a handle it defines.
        let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        (!found.is_null()).then_some(found)
    }

    /// Which run of `pid` this is, so that a pid used again is not taken for the process before.
    fn pid_version(pid: i32) -> Option<i32> {
        let mut identifiers = UniqueIdentifiers::default();
        let size = c_int::try_from(size_of::<UniqueIdentifiers>()).expect("a small struct");
        // SAFETY: `identifiers` is valid for `size` bytes of writes, which is the most this
        // writes, and any bytes are a valid value of it.
        let wrote = unsafe {
            libc::proc_pidinfo(
                pid,
                PROC_PIDUNIQIDENTIFIERINFO,
                0,
                std::ptr::from_mut(&mut identifiers).cast(),
                size,
            )
        };
        (wrote == size).then_some(identifiers.version)
    }

    pub(super) fn charged_to(pid: u32) -> Option<PathBuf> {
        let attribution = symbol(c"responsibility_get_attribution_for_audittoken")?;
        let binary_path = symbol(c"responsibility_identity_get_binary_path")?;
        let release = symbol(c"responsibility_identity_release")?;
        // SAFETY: each symbol is the function of that name, whose signature was measured in
        // `docs/observations/macos-27.2.1.md`.
        let (attribution, binary_path, release) = unsafe {
            (
                std::mem::transmute::<*mut c_void, Attribution>(attribution),
                std::mem::transmute::<*mut c_void, BinaryPath>(binary_path),
                std::mem::transmute::<*mut c_void, Release>(release),
            )
        };
        let mut token: AuditToken = [0; 8];
        token[TOKEN_PID] = pid;
        token[TOKEN_PID_VERSION] = pid_version(i32::try_from(pid).ok()?)?.cast_unsigned();
        // SAFETY: `token` outlives the call, which only reads it.
        let identity = unsafe { attribution(&raw const token, 0) };
        if identity.is_null() {
            return None;
        }
        // SAFETY: `identity` is not null and not yet released.
        let path = unsafe { binary_path(identity) };
        let path = (!path.is_null()).then(|| {
            // SAFETY: a path the identity holds is a null-terminated string that lives as long
            // as it does, and it is copied here.
            let path = unsafe { CStr::from_ptr(path) };
            PathBuf::from(OsStr::from_bytes(path.to_bytes()))
        });
        // SAFETY: nothing above borrowed from `identity` is used after this.
        unsafe { release(identity) };
        path
    }

    /// Spawn attributes that replace the calling process and charge the program to its own app.
    #[derive(Debug)]
    pub(super) struct Attributes(libc::posix_spawnattr_t);

    impl Attributes {
        pub(super) fn in_place_and_disclaimed() -> io::Result<Attributes> {
            let set_disclaim = symbol(c"responsibility_spawnattrs_setdisclaim")
                .ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;
            // SAFETY: the symbol is the function of that name, whose signature was measured in
            // `docs/observations/macos-27.2.1.md`.
            let set_disclaim =
                unsafe { std::mem::transmute::<*mut c_void, SetDisclaim>(set_disclaim) };
            let mut attributes = std::ptr::null_mut();
            // SAFETY: init writes the pointer it is given.
            succeeded(unsafe { libc::posix_spawnattr_init(&raw mut attributes) })?;
            let mut made = Attributes(attributes);
            let flags = libc::c_short::try_from(libc::POSIX_SPAWN_SETEXEC).expect("a small flag");
            // SAFETY: `made` holds initialized attributes.
            succeeded(unsafe { libc::posix_spawnattr_setflags(&raw mut made.0, flags) })?;
            // SAFETY: as above.
            succeeded(unsafe { set_disclaim(&raw mut made.0, 1) })?;
            Ok(made)
        }

        pub(super) fn exec(
            &self,
            program: &CString,
            argv: &[*mut c_char],
            envp: &[*mut c_char],
        ) -> io::Error {
            // SAFETY: every pointer is to a null-terminated string, or ends a list of them, and
            // outlives the call. With SETEXEC no pid is written.
            let failed = unsafe {
                libc::posix_spawn(
                    std::ptr::null_mut(),
                    program.as_ptr(),
                    std::ptr::null(),
                    &raw const self.0,
                    argv.as_ptr(),
                    envp.as_ptr(),
                )
            };
            io::Error::from_raw_os_error(failed)
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: the attributes were initialized, and nothing uses them after this.
            unsafe { libc::posix_spawnattr_destroy(&raw mut self.0) };
        }
    }

    fn succeeded(failed: c_int) -> io::Result<()> {
        if failed == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(failed)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let root = std::env::temp_dir()
                .join(format!("zeno-responsibility-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Scratch(std::fs::canonicalize(root).unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Anything but "no such file" leaves the question open: a file stands where a directory
    /// would have to be, and a name too long to look up says nothing about a deleted app.
    #[test]
    fn a_path_that_cannot_be_looked_at_is_not_gone() {
        let scratch = Scratch::new("unknown");
        std::fs::write(scratch.0.join("file"), "").unwrap();
        assert!(is_gone(&scratch.0.join("nothing")));
        assert!(!is_gone(&scratch.0));
        assert!(!is_gone(&scratch.0.join("file/zeno-daemon")));
        assert!(!is_gone(&scratch.0.join("x".repeat(300))));
    }

    #[test]
    fn a_bundles_two_daemons_lead_to_each_other_and_no_other_path_does() {
        let helper = Path::new(
            "/Applications/Zeno.app/Contents/Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon",
        );
        let main = Path::new("/Applications/Zeno.app/Contents/MacOS/zeno-daemon-main");
        assert_eq!(main_of(helper).as_deref(), Some(main));
        assert_eq!(helper_of(main), helper);
        for other in [
            "/Applications/Zeno.app/Contents/MacOS/zeno-daemon",
            "/home/dev/.zeno/daemon/0.39.0/zeno-daemon",
            "/src/zeno/Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon",
            "/src/zeno/MacOS/zeno-daemon-main",
        ] {
            assert_eq!(main_of(Path::new(other)), None, "{other}");
            assert_eq!(helper_of(Path::new(other)), Path::new(other));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_program_started_as_its_own_app_is_charged_to_itself() {
        use std::os::unix::process::CommandExt;

        let sleep = Path::new("/bin/sleep");
        let own = AsOwn::prepare(sleep, ["60"], std::iter::empty::<(&str, &str)>()).unwrap();
        let mut command = std::process::Command::new(sleep);
        // SAFETY: `exec` makes one system call and allocates nothing.
        unsafe { command.pre_exec(move || Err(own.exec())) };
        let mut child = command.spawn().unwrap();
        let charged = charged_to(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(charged.as_deref(), Some(sleep));
        assert_eq!(charged_to(child.id()), None, "a process that has ended");
    }
}
