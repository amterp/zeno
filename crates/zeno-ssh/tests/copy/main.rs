//! Copies between two directories on this machine. Both ends run the scripts a far machine runs,
//! so what is held here is everything but the connection.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use zeno_ssh::copy::{self, End, Failure, Measured, Target, Watch, measure};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name =
            format!("zeno-copy-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        fs::create_dir_all(root.join("from")).unwrap();
        fs::create_dir_all(root.join("to")).unwrap();
        Scratch(root)
    }

    fn from(&self, name: &str) -> PathBuf {
        self.0.join("from").join(name)
    }

    fn to(&self, name: &str) -> PathBuf {
        self.0.join("to").join(name)
    }

    fn copy(&self, name: &str) -> Result<String, Failure> {
        copy_to(&self.from(name), Target::Into(text(&self.0.join("to"))), &Watch::default())
    }

    /// Every name in the target directory, hidden ones too, which is where a copy that failed
    /// would leave something.
    fn arrived(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.0.join("to"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn measured(path: &Path) -> Result<Measured, Failure> {
    measure(&End::Here, &[text(path).to_string()], &Watch::default()).map(|all| all[0])
}

fn copy_to(from: &Path, target: Target<'_>, watch: &Watch) -> Result<String, Failure> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed).to_string();
    let measured = measured(from).unwrap();
    copy::copy(&End::Here, text(from), measured, &End::Here, target, &id, watch)
}

/// Bytes that neither repeat nor compress, so a block lost, doubled or moved is seen.
fn bytes(count: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    })
    .flatten()
    .take(count)
    .collect()
}

/// The permissions a new file or folder is not given, as a copy is not.
fn umask() -> u32 {
    let said = Command::new("sh").args(["-c", "umask"]).output().unwrap().stdout;
    u32::from_str_radix(std::str::from_utf8(&said).unwrap().trim(), 8).unwrap()
}

#[test]
fn a_file_arrives_whole_with_its_mode_and_time() {
    let scratch = Scratch::new();
    for size in [0, 1, 511, 512, 65_536, 3_000_001] {
        let name = format!("size {size}.bin");
        let from = scratch.from(&name);
        fs::write(&from, bytes(size)).unwrap();
        fs::set_permissions(&from, fs::Permissions::from_mode(0o750)).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::File::options().write(true).open(&from).unwrap().set_modified(old).unwrap();

        assert_eq!(scratch.copy(&name).unwrap(), text(&scratch.to(&name)));
        assert_eq!(fs::read(scratch.to(&name)).unwrap(), bytes(size), "{name}");
        let arrived = fs::metadata(scratch.to(&name)).unwrap();
        assert_eq!(arrived.permissions().mode() & 0o777, 0o750 & !umask());
        assert_eq!(arrived.modified().unwrap(), old);
    }
}

#[test]
fn a_folder_arrives_with_its_links_its_empty_folders_and_what_is_executable() {
    let scratch = Scratch::new();
    let from = scratch.from("tree");
    fs::create_dir_all(from.join("inner/empty")).unwrap();
    fs::write(from.join("inner/data"), bytes(200_000)).unwrap();
    fs::write(from.join(".hidden"), "h").unwrap();
    fs::write(from.join("run"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(from.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("inner/data", from.join("link")).unwrap();
    symlink("nowhere at all", from.join("dangling")).unwrap();

    fs::set_permissions(&from, fs::Permissions::from_mode(0o755)).unwrap();
    let held = Measured { folder: true, bytes: 200_000 + 1 + 10, entries: 8, mode: 0o755 };
    assert_eq!(measured(&from), Ok(held));
    scratch.copy("tree").unwrap();
    let to = scratch.to("tree");
    assert_eq!(fs::read(to.join("inner/data")).unwrap(), bytes(200_000));
    assert_eq!(fs::read_to_string(to.join(".hidden")).unwrap(), "h");
    assert!(fs::read_dir(to.join("inner/empty")).unwrap().next().is_none());
    assert_eq!(
        fs::metadata(to.join("run")).unwrap().permissions().mode() & 0o777,
        0o755 & !umask()
    );
    assert_eq!(fs::read_link(to.join("link")).unwrap(), Path::new("inner/data"));
    assert_eq!(fs::read_link(to.join("dangling")).unwrap(), Path::new("nowhere at all"));
    assert_eq!(scratch.arrived(), ["tree"]);
}

#[test]
fn a_copy_has_the_permissions_of_what_it_is_a_copy_of() {
    let scratch = Scratch::new();
    let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let mask = umask();
    for (name, bits) in [("plain", 0o644), ("closed", 0o444)] {
        fs::write(scratch.from(name), name).unwrap();
        fs::set_permissions(scratch.from(name), fs::Permissions::from_mode(bits)).unwrap();
        scratch.copy(name).unwrap();
        assert_eq!(mode(scratch.to(name)), bits & !mask, "{name}");
    }
    fs::create_dir_all(scratch.from("tree/inner")).unwrap();
    fs::write(scratch.from("tree/inner/file"), "").unwrap();
    for folder in ["tree/inner", "tree"] {
        fs::set_permissions(scratch.from(folder), fs::Permissions::from_mode(0o555)).unwrap();
    }
    scratch.copy("tree").unwrap();
    let modes = ["tree", "tree/inner"].map(|name| mode(scratch.to(name)));
    let left = scratch.arrived();
    for folder in ["from/tree", "from/tree/inner", "to/tree", "to/tree/inner"] {
        // So that the scratch directory can be removed.
        fs::set_permissions(scratch.0.join(folder), fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(modes, [0o555 & !mask; 2]);
    assert_eq!(left, ["closed", "plain", "tree"]);

    fs::create_dir(scratch.from("private")).unwrap();
    fs::set_permissions(scratch.from("private"), fs::Permissions::from_mode(0o700)).unwrap();
    symlink("private", scratch.from("link")).unwrap();
    for name in ["private", "link"] {
        scratch.copy(name).unwrap();
        assert_eq!(mode(scratch.to(name)), 0o700, "{name}");
    }
}

#[test]
fn a_path_through_a_link_and_back_up_is_read_and_written_where_the_system_says() {
    let scratch = Scratch::new();
    for side in ["from", "to"] {
        fs::create_dir_all(scratch.0.join(side).join("real/below")).unwrap();
        symlink("real/below", scratch.0.join(side).join("link")).unwrap();
        // The same length, so that only the contents tell one from the other.
        fs::write(scratch.0.join(side).join("report"), "wrong").unwrap();
    }
    fs::write(scratch.from("real/report"), "right").unwrap();

    let there = scratch.to("link/../report");
    let from = scratch.from("link/../report");
    copy_to(&from, Target::Replacing(text(&there)), &Watch::default()).unwrap();
    assert_eq!(fs::read_to_string(scratch.to("real/report")).unwrap(), "right");
    assert_eq!(fs::read_to_string(scratch.to("report")).unwrap(), "wrong");
}

#[test]
fn a_folder_named_with_a_slash_keeps_its_name() {
    let scratch = Scratch::new();
    fs::create_dir(scratch.from("photos")).unwrap();
    assert_eq!(scratch.copy("photos/").unwrap(), text(&scratch.to("photos")));
}

#[test]
fn a_link_given_by_itself_is_followed() {
    let scratch = Scratch::new();
    fs::write(scratch.from("real"), "contents").unwrap();
    symlink("real", scratch.from("link")).unwrap();
    scratch.copy("link").unwrap();
    let arrived = fs::symlink_metadata(scratch.to("link")).unwrap();
    assert!(arrived.is_file());
    assert_eq!(fs::read_to_string(scratch.to("link")).unwrap(), "contents");
}

#[test]
fn names_a_shell_or_tar_could_misread_arrive_as_they_are() {
    let scratch = Scratch::new();
    let names = [
        "-rf",
        "--version",
        "@list",
        "it's \"quoted\" $HOME `id` \\n",
        "*",
        "[a]?",
        " spaces ",
        "a:b",
        ".hidden",
        "..two dots",
        "smørrebrød 日本",
        // An e and an acute accent apart, as macOS's own programs often write it.
        "cafe\u{301}",
    ];
    for name in names {
        fs::write(scratch.from(name), name).unwrap();
        assert_eq!(scratch.copy(name).unwrap(), text(&scratch.to(name)));
        assert_eq!(fs::read_to_string(scratch.to(name)).unwrap(), name);
    }
    let mut expected = names.map(str::to_string).to_vec();
    expected.sort();
    assert_eq!(scratch.arrived(), expected);
}

#[test]
fn a_taken_name_gets_a_number_and_nothing_is_replaced() {
    let scratch = Scratch::new();
    for name in ["notes.txt", ".env", "archive.tar.gz"] {
        fs::write(scratch.from(name), "new").unwrap();
        fs::write(scratch.to(name), "old").unwrap();
    }
    fs::create_dir(scratch.from("v1.2")).unwrap();
    fs::write(scratch.from("v1.2/inside"), "new").unwrap();
    fs::create_dir(scratch.to("v1.2")).unwrap();
    symlink("nowhere", scratch.to("notes 2.txt")).unwrap();

    assert_eq!(scratch.copy("notes.txt").unwrap(), text(&scratch.to("notes 3.txt")));
    assert_eq!(scratch.copy(".env").unwrap(), text(&scratch.to(".env 2")));
    assert_eq!(scratch.copy("archive.tar.gz").unwrap(), text(&scratch.to("archive.tar 2.gz")));
    assert_eq!(scratch.copy("v1.2").unwrap(), text(&scratch.to("v1.2 2")));
    assert_eq!(scratch.copy("v1.2").unwrap(), text(&scratch.to("v1.2 3")));

    assert_eq!(fs::read_to_string(scratch.to("notes.txt")).unwrap(), "old");
    assert_eq!(fs::read_to_string(scratch.to("notes 3.txt")).unwrap(), "new");
    assert!(fs::read_dir(scratch.to("v1.2")).unwrap().next().is_none());
    assert_eq!(fs::read_to_string(scratch.to("v1.2 3/inside")).unwrap(), "new");
}

#[test]
fn copies_to_one_name_at_the_same_moment_each_get_their_own() {
    let scratch = Scratch::new();
    fs::write(scratch.from("same"), bytes(100_000)).unwrap();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| scratch.copy("same").unwrap());
        }
    });
    let mut expected: Vec<String> = (2..=8).map(|number| format!("same {number}")).collect();
    expected.insert(0, "same".to_string());
    assert_eq!(scratch.arrived(), expected);
}

#[test]
fn a_file_and_a_folder_of_one_name_at_the_same_moment_stay_apart() {
    let scratch = Scratch::new();
    for side in ["file", "folder/notes"] {
        fs::create_dir_all(scratch.from(side)).unwrap();
    }
    fs::write(scratch.from("file/notes"), "a file").unwrap();
    fs::write(scratch.from("folder/notes/inside"), "a folder").unwrap();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let file = scratch.copy("file/notes").unwrap();
                assert_eq!(fs::read_to_string(file).unwrap(), "a file");
            });
            scope.spawn(|| {
                let folder = scratch.copy("folder/notes").unwrap();
                let inside: Vec<_> = fs::read_dir(folder).unwrap().collect();
                assert_eq!(inside.len(), 1, "{inside:?}");
            });
        }
    });
    assert_eq!(scratch.arrived().len(), 16);
}

#[test]
fn a_path_to_replace_is_replaced_at_once_and_a_folder_there_is_not() {
    let scratch = Scratch::new();
    fs::write(scratch.from("new"), "new").unwrap();
    fs::write(scratch.to("at.txt"), "old").unwrap();
    fs::create_dir(scratch.to("folder")).unwrap();
    let watch = Watch::default();
    let replace = |at: &Path| copy_to(&scratch.from("new"), Target::Replacing(text(at)), &watch);

    assert_eq!(replace(&scratch.to("at.txt")).unwrap(), text(&scratch.to("at.txt")));
    assert_eq!(fs::read_to_string(scratch.to("at.txt")).unwrap(), "new");
    let refused = replace(&scratch.to("folder")).unwrap_err();
    assert!(matches!(&refused, Failure::Failed(why) if why.contains("is a folder")), "{refused:?}");
    assert_eq!(scratch.arrived(), ["at.txt", "folder"]);
}

#[test]
fn what_cannot_be_copied_is_named_before_anything_is_sent() {
    let scratch = Scratch::new();
    let missing = scratch.from("missing");
    assert_eq!(
        measured(&missing),
        Err(Failure::Failed(format!("{} does not exist", missing.display())))
    );

    fs::create_dir(scratch.from("odd")).unwrap();
    let pipe = Command::new("mkfifo").arg(scratch.from("odd/pipe")).status();
    assert!(pipe.unwrap().success());
    let refused = measured(&scratch.from("odd"));
    let Err(Failure::Failed(why)) = refused else { panic!("{refused:?}") };
    assert!(why.ends_with("odd/pipe is not a file, a folder or a link"), "{why}");

    fs::create_dir(scratch.from("closed")).unwrap();
    fs::write(scratch.from("closed/secret"), "secret").unwrap();
    fs::write(scratch.from("closed/zero"), "").unwrap();
    fs::set_permissions(scratch.from("closed/secret"), fs::Permissions::from_mode(0o0)).unwrap();
    let refused = measured(&scratch.from("closed"));
    let Err(Failure::Failed(why)) = refused else { panic!("{refused:?}") };
    assert!(why.contains("secret") && why.contains("Permission denied"), "{why}");
}

#[test]
fn a_source_that_fails_part_way_leaves_nothing() {
    let scratch = Scratch::new();
    let from = scratch.from("tree");
    fs::create_dir(&from).unwrap();
    fs::write(from.join("a"), bytes(1_000_000)).unwrap();
    fs::write(from.join("z"), "secret").unwrap();
    let measured = measured(&from).unwrap();
    fs::set_permissions(from.join("z"), fs::Permissions::from_mode(0o0)).unwrap();

    let to = scratch.0.join("to");
    let target = Target::Into(text(&to));
    let watch = Watch::default();
    let failed = copy::copy(&End::Here, text(&from), measured, &End::Here, target, "x", &watch);
    assert!(matches!(&failed, Err(Failure::Failed(_))), "{failed:?}");
    assert!(scratch.arrived().is_empty(), "{:?}", scratch.arrived());
}

#[test]
fn a_source_that_changed_since_it_was_measured_leaves_nothing() {
    let scratch = Scratch::new();
    fs::write(scratch.from("log"), "one").unwrap();
    let measured = measured(&scratch.from("log")).unwrap();
    fs::write(scratch.from("log"), "one and two").unwrap();
    let to = scratch.0.join("to");
    let from = scratch.from("log");
    let failed = copy::copy(
        &End::Here,
        text(&from),
        measured,
        &End::Here,
        Target::Into(text(&to)),
        "x",
        &Watch::default(),
    );
    let Err(Failure::Failed(why)) = failed else { panic!("{failed:?}") };
    assert!(why.contains("11 of 3 bytes"), "{why}");
    assert!(scratch.arrived().is_empty());
}

/// The copy is whole when the folder was listed before anything arrived in it.
#[test]
fn a_folder_copied_into_itself_ends_and_leaves_nothing_in_part() {
    let scratch = Scratch::new();
    let from = scratch.from("tree");
    fs::create_dir(&from).unwrap();
    fs::write(from.join("data"), bytes(3_000_000)).unwrap();
    match copy_to(&from, Target::Into(text(&from)), &Watch::default()) {
        Ok(copied) => {
            let copied = Path::new(&copied);
            assert_eq!(fs::read(copied.join("data")).unwrap(), bytes(3_000_000));
            assert_eq!(fs::read_dir(copied).unwrap().count(), 1);
            assert_eq!(fs::read_dir(&from).unwrap().count(), 2);
        }
        Err(Failure::Failed(_)) => assert_eq!(fs::read_dir(&from).unwrap().count(), 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_target_that_cannot_take_it_says_why() {
    let scratch = Scratch::new();
    fs::write(scratch.from("big"), bytes(5_000_000)).unwrap();
    let watch = Watch::default();
    let nowhere = scratch.0.join("nowhere");
    let into =
        |directory: &Path| copy_to(&scratch.from("big"), Target::Into(text(directory)), &watch);
    assert_eq!(
        into(&nowhere),
        Err(Failure::Failed(format!("there is no folder {}", nowhere.display())))
    );
    let closed = scratch.0.join("to");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o500)).unwrap();
    let refused = into(&closed);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(&refused, Err(Failure::Failed(why)) if why.contains("Permission denied")),
        "{refused:?}"
    );
}

/// As in a daemon, whose threads leave SIGTERM to the one that waits for it.
fn block_sigterm() {
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes the set, and the others read or change only it and this
    // thread's mask.
    unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        libc::sigaddset(set.as_mut_ptr(), libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), std::ptr::null_mut());
    }
}

#[test]
fn a_canceled_copy_leaves_nothing_and_says_so() {
    let scratch = Scratch::new();
    fs::File::create(scratch.from("big")).unwrap().set_len(4 << 30).unwrap();
    let watch = Watch::default();
    let to = scratch.0.join("to");
    let ended = std::thread::scope(|scope| {
        let copying = scope.spawn(|| {
            block_sigterm();
            copy_to(&scratch.from("big"), Target::Into(text(&to)), &watch)
        });
        while watch.moved_bytes() < 1 << 20 {
            assert!(!copying.is_finished(), "it ended before it was canceled");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(scratch.arrived().len(), 1, "only a private name is there meanwhile");
        assert!(scratch.arrived()[0].starts_with(".zeno-copy-"));
        watch.cancel();
        copying.join().unwrap()
    });
    assert_eq!(ended, Err(Failure::Canceled));
    assert!(scratch.arrived().is_empty(), "{:?}", scratch.arrived());

    let again = copy_to(&scratch.from("big"), Target::Into(text(&to)), &watch);
    assert_eq!(again, Err(Failure::Canceled), "a canceled watch starts nothing");
}

#[test]
fn progress_reaches_about_what_was_measured() {
    let scratch = Scratch::new();
    fs::write(scratch.from("data"), bytes(2_000_000)).unwrap();
    let watch = Watch::default();
    let to = scratch.0.join("to");
    copy_to(&scratch.from("data"), Target::Into(text(&to)), &watch).unwrap();
    let moved = watch.moved_bytes();
    assert!((2_000_000..2_100_000).contains(&moved), "{moved}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_macs_extended_attributes_do_not_arrive_as_files() {
    let scratch = Scratch::new();
    fs::create_dir(scratch.from("tree")).unwrap();
    for name in ["tree/tagged", "tagged"] {
        fs::write(scratch.from(name), "contents").unwrap();
        let set = Command::new("/usr/bin/xattr")
            .args(["-w", "com.example.note", "a note"])
            .arg(scratch.from(name))
            .status();
        assert!(set.unwrap().success());
    }
    scratch.copy("tagged").unwrap();
    scratch.copy("tree").unwrap();
    assert_eq!(scratch.arrived(), ["tagged", "tree"]);
    let inside: Vec<_> = fs::read_dir(scratch.to("tree")).unwrap().collect();
    assert_eq!(inside.len(), 1, "{inside:?}");
}

#[test]
fn a_path_that_names_nothing_to_copy_is_refused() {
    let scratch = Scratch::new();
    let file = Measured { folder: false, bytes: 0, entries: 1, mode: 0o644 };
    let to = scratch.0.join("to");
    for path in ["relative", "/", "/a/..", "/a/.", "/a\nb"] {
        let refused = copy::copy(
            &End::Here,
            path,
            file,
            &End::Here,
            Target::Into(text(&to)),
            "x",
            &Watch::default(),
        );
        assert!(matches!(refused, Err(Failure::Failed(_))), "{path:?}: {refused:?}");
    }
}
