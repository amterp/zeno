//! Directories copied from the machine an app runs on to a machine an SSH link reaches: a
//! person's harness directories, and the harness directories of installed packages.
//!
//! Each kind goes to a directory of its own there (`install::synced_harnesses`,
//! `install::synced_packages`), which that machine's daemon loads below its own. So a machine
//! whose own harness directories are kept by its dotfiles keeps them, and keeps them in use. The
//! copy replaces the synced directory whole, so a directory removed here is removed there at the
//! next sync.
//!
//! Only files inside a directory sent go, read by [`muster_adapters::contained`]: a link inside
//! one is followed only to a file inside the same directory, since a harness directory may be
//! copied from someone else and a link out of it could otherwise send any file this machine
//! holds to another machine.

use std::io;
use std::path::{Path, PathBuf};

use muster_adapters::contained::{self, Entry, Rules};
use muster_daemon_proto::install;
use muster_ssh::quoted;
use sha2::{Digest, Sha256};

use crate::remote::{Far, Installed};

/// The most files and directories one harness directory may hold and still be synced. A harness
/// directory holds a manifest, an adapter and a few hook scripts; one with thousands of files is
/// most likely a checkout or a build left in it.
pub const DIRECTORY_ENTRIES: usize = 256;

/// The most bytes one harness directory may hold and still be synced.
pub const DIRECTORY_BYTES: u64 = 4 * 1024 * 1024;

/// The most bytes one sync's archive holds. Directories past it are left out, in name order.
pub const SYNC_BYTES: u64 = 16 * 1024 * 1024;

/// The file a sync leaves in the synced directory, holding its archive's digest. Hidden, so the
/// loader passes over it as it does any name starting with a dot. Every file a sync unpacks is
/// dated 1970, so this digest is also how the far daemon tells one sync from the next.
pub const STAMP: &str = ".synced";

/// The file a sync puts in each directory it makes beside the synced path before unpacking into
/// it, so a later sync clears only what a sync left: a directory named like one, a person's
/// backup say, is never its to remove.
const MADE: &str = ".made-by-sync";

/// One kind of directory a sync carries: what to call it, how much one may hold, and where it
/// goes on the far machine.
#[derive(Debug)]
pub struct Kind {
    /// What the kind is called in a sentence, plural: "harness directories".
    pub what: &'static str,
    /// What the far machine's daemon goes on using when a sync fails.
    pub kept: &'static str,
    /// What a link no sync made could lead to, which a sync must never replace.
    pub own: &'static str,
    pub rules: Rules,
    /// Where the kind goes in a Muster home.
    pub far: fn(&Path) -> PathBuf,
}

/// A person's harness directories, `~/.muster/harnesses/`.
pub const HARNESSES: Kind = Kind {
    what: "harness directories",
    kept: "detects with whatever it had",
    own: "the machine's own harness directories",
    rules: Rules {
        entries: DIRECTORY_ENTRIES,
        bytes: DIRECTORY_BYTES,
        most: "the most one harness directory may sync",
        outside: "a sync sends nothing from outside a harness directory",
    },
    far: install::synced_harnesses,
};

/// The harness directories of installed packages, `~/.muster/packages/<name>/harnesses/`, each
/// under its package's name with the package's record, so the far daemon knows which package
/// and commit each came from. Plugins and themes stay here: plugins reach a daemon with the
/// plugin push, and only the app reads a theme.
pub const PACKAGES: Kind = Kind {
    what: "package harness directories",
    kept: "detects with the package harness directories it had",
    own: "files of the machine's own",
    rules: HARNESSES.rules,
    far: install::synced_packages,
};

/// A directory, or a single file, to send, and the path it goes under in the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: PathBuf,
    pub path: PathBuf,
    /// The directory links in `path` may lead into, when wider than `path` itself.
    pub within: Option<PathBuf>,
}

/// What a sync sends: every item that can go, as one archive.
#[derive(Debug)]
pub struct Packed {
    pub archive: Vec<u8>,
    /// The archive's SHA-256, which the far machine keeps beside what it unpacked.
    pub stamp: String,
    /// The items in the archive, by the name each went under.
    pub directories: Vec<String>,
    /// The directories that cannot go, each with why.
    pub left_out: Vec<LeftOut>,
}

/// A directory a sync does not send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub directory: PathBuf,
    /// Worded to follow "it is not synced because".
    pub problem: String,
}

/// What a sync did on the far machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Synced {
    /// The far machine already had this archive's directories. `left_out` stayed behind, as
    /// they did the last time.
    Unchanged { left_out: Vec<LeftOut> },
    /// The far machine's synced directory now holds these directories and nothing else.
    Copied { directories: Vec<String>, left_out: Vec<LeftOut> },
    /// Syncing is off, and the synced directory a sync left there is gone.
    Removed,
    /// Syncing is off, and nothing a sync left was there.
    Nothing,
}

/// The two empty blocks that end a tar archive, which the builder writes when it finishes.
const TRAILER: usize = 1024;

/// Every harness directory under `root`, each under its own name. A root that is not there
/// holds none, which a sync takes to mean that none should be on the far machine.
pub fn harness_items(root: &Path) -> io::Result<Vec<Item>> {
    let found = match muster_adapters::directory::directories(root) {
        Ok(found) => found,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    Ok(found
        .into_iter()
        .filter_map(|path| Some(Item { name: path.file_name()?.into(), path, within: None }))
        .collect())
}

/// Every harness directory of every package installed under `root`, each under
/// `<package>/harnesses/<id>` by the package's directory name, with each package's record
/// beside them. A package with no
/// harness directories sends nothing.
pub fn package_items(root: &Path) -> Vec<Item> {
    let mut items = Vec::new();
    for package in muster_core::packages::installed(root) {
        let name = PathBuf::from(muster_core::packages::directory_name(&package.record.name));
        let harnesses = package.kind(muster_core::packages::HARNESSES);
        let found = muster_adapters::directory::directories(&harnesses).unwrap_or_default();
        if found.is_empty() {
            continue;
        }
        items.push(Item {
            name: name.join(muster_core::packages::RECORD),
            path: package.directory.join(muster_core::packages::RECORD),
            within: None,
        });
        for path in found {
            let Some(id) = path.file_name() else { continue };
            items.push(Item {
                name: name.join(muster_core::packages::HARNESSES).join(id),
                path,
                within: Some(package.directory.clone()),
            });
        }
    }
    items
}

/// Packs every harness directory under `root` that can go.
pub fn pack_harnesses(root: &Path) -> io::Result<Packed> {
    pack(harness_items(root)?, &HARNESSES)
}

/// Packs every item that can go under `kind`'s rules, in the order given.
pub fn pack(items: Vec<Item>, kind: &Kind) -> io::Result<Packed> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut directories = Vec::new();
    let mut left_out = Vec::new();
    for Item { name, path: directory, within } in items {
        let read = if std::fs::symlink_metadata(&directory).is_ok_and(|found| found.is_file()) {
            single_file(&directory)
        } else {
            let bound = within.as_deref().unwrap_or(&directory);
            contained::gather_within(&directory, bound, &kind.rules)
        };
        let entries = match read {
            Ok(entries) => entries,
            Err(problem) => {
                left_out.push(LeftOut { directory, problem });
                continue;
            }
        };
        let before = builder.get_ref().len();
        let within = |path: PathBuf| {
            if path.as_os_str().is_empty() { name.clone() } else { name.join(path) }
        };
        for entry in entries {
            match entry {
                Entry::Directory { path, mode } => {
                    let mut header = header(mode);
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_size(0);
                    builder.append_data(&mut header, within(path), io::empty())?;
                }
                Entry::File { path, bytes, mode } => {
                    let mut header = header(mode);
                    header.set_size(bytes.len() as u64);
                    builder.append_data(&mut header, within(path), bytes.as_slice())?;
                }
            }
        }
        // Measured as written, headers, padding and long names included, with room for the
        // trailer that ends the archive.
        if (builder.get_ref().len() + TRAILER) as u64 > SYNC_BYTES {
            builder.get_mut().truncate(before);
            left_out.push(LeftOut {
                directory,
                problem: format!(
                    "the {} before it in name order already fill the {} MiB one sync sends",
                    kind.what,
                    SYNC_BYTES / 1024 / 1024
                ),
            });
            continue;
        }
        directories.push(name.to_string_lossy().into_owned());
    }
    let archive = builder.into_inner()?;
    let stamp = format!("{:x}", Sha256::digest(&archive));
    Ok(Packed { archive, stamp, directories, left_out })
}

/// A plain file sent whole, with its permission bits.
fn single_file(path: &Path) -> Result<Vec<Entry>, String> {
    use std::os::unix::fs::PermissionsExt;
    let unreadable = |error: io::Error| format!("the file could not be read: {error}");
    let mode = std::fs::metadata(path).map_err(unreadable)?.permissions().mode() & 0o777;
    let bytes = std::fs::read(path).map_err(unreadable)?;
    Ok(vec![Entry::File { path: PathBuf::new(), bytes, mode }])
}

/// A header with nothing of this machine's in it, so the same files pack to the same bytes.
fn header(mode: u32) -> tar::Header {
    let mut header = tar::Header::new_ustar();
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header
}

/// Where `kind` goes on a machine with this install.
pub fn synced_there(installed: &Installed, kind: &Kind) -> PathBuf {
    let home = installed.commands.parent().unwrap_or(Path::new("/"));
    (kind.far)(home)
}

/// [`sync`] for a person's harness directories in `harnesses`, or none.
pub fn sync_harnesses(
    remote: &impl Far,
    installed: &Installed,
    harnesses: Option<&Path>,
) -> Result<Synced, String> {
    let items = harnesses
        .map(|root| {
            harness_items(root).map_err(|error| {
                format!(
                    "could not read the harness directories in {} ({error}), so none were \
                     synced to {}",
                    root.display(),
                    remote.host()
                )
            })
        })
        .transpose()?;
    sync(remote, installed, &HARNESSES, items)
}

/// [`sync`] for the harness directories of the packages installed under `packages`. None
/// installed is the same as none sent: the far machine's synced copy is removed.
pub fn sync_packages(
    remote: &impl Far,
    installed: &Installed,
    packages: Option<&Path>,
) -> Result<Synced, String> {
    let items = packages.map(package_items).filter(|items| !items.is_empty());
    sync(remote, installed, &PACKAGES, items)
}

/// Makes the far machine's synced directory for `kind` hold `items`, or, with none, removes the
/// one a sync left there. Writes nowhere else: the far machine's own directories are never
/// touched.
pub fn sync(
    remote: &impl Far,
    installed: &Installed,
    kind: &Kind,
    items: Option<Vec<Item>>,
) -> Result<Synced, String> {
    let there = synced_there(installed, kind);
    let Some(items) = items else {
        let said = remote.shell(&remove_script(&there))?;
        return Ok(if said.trim() == "removed" { Synced::Removed } else { Synced::Nothing });
    };
    let packed = pack(items, kind).map_err(|error| {
        format!(
            "could not pack the {} ({error}), so none were synced to {}",
            kind.what,
            remote.host()
        )
    })?;
    let said =
        remote.shell_on(&sync_script(&there, &packed.stamp), &packed.archive).map_err(|error| {
            format!(
                "could not copy the {what} to {there} on {host} ({error}), so that machine \
                 {kept}. Check that {host} has `tar`, an `mv` that takes -T (-h on macOS), and \
                 room in its home directory.",
                what = kind.what,
                kept = kind.kept,
                there = there.display(),
                host = remote.host(),
            )
        })?;
    match said.trim() {
        "unchanged" => Ok(Synced::Unchanged { left_out: packed.left_out }),
        "link-in-the-way" => Err(format!(
            "{there} on {host}, or the directory holding it, is a link no sync made, so \
             nothing was copied there: it could lead to {own}, which a sync must never replace. \
             Remove the link on {host}, or make the directory holding it a plain one, to let the \
             sync use the path.",
            there = there.display(),
            host = remote.host(),
            own = kind.own,
        )),
        "not-made-by-a-sync" => Err(format!(
            "{there} on {host} is there and no sync made it, so nothing was copied there and \
             it was left as it is. A sync keeps that path as a link it makes itself, and a \
             directory there, or a link to one without a sync's stamp, may be {own}, which a \
             sync must never replace. Move it aside on {host} to let the sync use the path.",
            there = there.display(),
            host = remote.host(),
            own = kind.own,
        )),
        _ => Ok(Synced::Copied { directories: packed.directories, left_out: packed.left_out }),
    }
}

/// Unpacks the archive on standard input into a directory beside the synced path, then points the
/// path at it by renaming a new link over the old one: one `rename`, so a reader finds the whole of
/// one sync or the whole of the next and never a missing directory, and a failure anywhere before
/// it leaves the last copy in use. Nothing happens when the copy there already holds this archive,
/// which its stamp says.
///
/// The path is replaced only when a sync made it: a link to a bare `harnesses.<pid>.<tag>` beside
/// it holding a stamp. Anything else there - a directory, a link elsewhere - could be the
/// machine's own harness directories, and the directory holding the path must not be a link
/// either. Each sync's directory carries its shell's pid, so two syncs at once never write into one
/// directory, and one an interrupted sync left is removed by the next once that pid has gone: only
/// one whose [`MADE`] holds its own name, so that a copy of one under another name is not, and
/// never the one the path names when it is removed. A sync points the path only at its own
/// directory, so once a sync's pid has gone the path can no longer come to name its directory, and
/// that check cannot be overtaken by another sync.
///
/// `mv` renames a link without following it only when told: `-h` on macOS and the BSDs, `-T` with
/// GNU and BusyBox. One that takes neither fails before anything changes.
fn sync_script(there: &Path, stamp: &str) -> String {
    let there = quoted(&there.to_string_lossy());
    let tag: String = stamp.chars().filter(char::is_ascii_alphanumeric).take(12).collect();
    let stamp = quoted(stamp);
    format!(
        "r={there}; p=\"${{r%/*}}\"; n=\"${{r##*/}}\"; c=; \
         answer() {{ cat > /dev/null; echo \"$1\"; exit 0; }}; \
         if [ -L \"$p\" ]; then answer link-in-the-way; fi; \
         if [ -L \"$r\" ]; then c=\"$(readlink \"$r\")\"; \
         case \"$c\" in */*) answer link-in-the-way;; \"$n\".[0-9]*.?*) ;; \
         *) answer link-in-the-way;; esac; \
         if [ -L \"$p/$c\" ] || [ ! -f \"$p/$c/{STAMP}\" ]; then answer not-made-by-a-sync; fi; \
         elif [ -e \"$r\" ]; then answer not-made-by-a-sync; fi; \
         if [ -n \"$c\" ] && [ \"$(cat \"$p/$c/{STAMP}\" 2>/dev/null)\" = {stamp} ]; then \
         answer unchanged; fi; \
         for d in \"$p/$n\".*; do b=\"${{d##*/}}\"; i=\"${{b#\"$n\".}}\"; i=\"${{i%%.*}}\"; \
         case \"$i\" in ''|*[!0-9]*) continue;; esac; \
         if kill -0 \"$i\" 2>/dev/null; then continue; fi; \
         if [ -L \"$d\" ]; then [ \"$b\" = \"$n.$i.link\" ] || continue; \
         elif [ \"$(cat \"$d/{MADE}\" 2>/dev/null)\" != \"$b\" ]; then continue; fi; \
         if [ \"$b\" = \"$(readlink \"$r\" 2>/dev/null)\" ]; then continue; fi; \
         rm -rf \"$d\"; done; \
         s=\"$n.$$.{tag}\"; l=\"$p/$n.$$.link\"; \
         case \"$(uname -s)\" in Darwin|*BSD|DragonFly) f=-h;; *) f=-T;; esac; \
         mkdir -p \"$p\" && rm -rf \"$p/$s\" \"$l\" && mkdir -m 700 \"$p/$s\" && printf %s \"$s\" > \"$p/$s/{MADE}\" && \
         tar -xf - -C \"$p/$s\" && printf %s {stamp} > \"$p/$s/{STAMP}\" && \
         ln -s \"$s\" \"$l\" && mv \"$f\" \"$l\" \"$r\" || {{ rm -rf \"$p/$s\" \"$l\"; exit 1; }}; \
         if [ -n \"$c\" ]; then rm -rf \"$p/$c\"; fi; echo synced"
    )
}

/// Removes the synced path and the directory it leads to, but only when a sync made them, as
/// [`sync_script`] tells, and never through a link at the directory holding it.
fn remove_script(there: &Path) -> String {
    let there = quoted(&there.to_string_lossy());
    format!(
        "r={there}; p=\"${{r%/*}}\"; n=\"${{r##*/}}\"; \
         if [ ! -L \"$p\" ] && [ -L \"$r\" ]; then c=\"$(readlink \"$r\")\"; \
         case \"$c\" in */*) exit 0;; \"$n\".[0-9]*.?*) ;; *) exit 0;; esac; \
         if [ ! -L \"$p/$c\" ] && [ -f \"$p/$c/{STAMP}\" ]; then \
         rm -f \"$r\" && rm -rf \"$p/$c\" && echo removed; fi; fi"
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::here::Here;

    fn scratch(name: &str) -> PathBuf {
        let root = PathBuf::from(format!("/tmp/muster-test/h{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// How many directories sit beside the synced path, after checking that the path is the
    /// sync's link to one of them.
    fn in_use_and_beside(home: &Path) -> usize {
        let synced = home.join("synced");
        let target = std::fs::read_link(synced.join("harnesses")).unwrap();
        assert!(synced.join(&target).join(STAMP).is_file(), "{target:?} holds a stamp");
        entries(&synced).iter().filter(|name| name.as_str() != "harnesses").count()
    }

    /// Runs a script as [`Here`] does, with `dir` first on its `PATH`, so a test can put a
    /// failing `mv` in front of the real one.
    struct PathFirst(PathBuf);

    impl Far for PathFirst {
        fn host(&self) -> &'static str {
            "here"
        }

        fn shell_on(&self, script: &str, input: &[u8]) -> Result<String, String> {
            let path = format!("{}:{}", self.0.display(), std::env::var("PATH").unwrap());
            Here.shell_on(&format!("PATH={}; {script}", quoted(&path)), input)
        }
    }

    fn installed_in(home: &Path) -> Installed {
        Installed::in_home(home)
    }

    fn names(archive: &[u8]) -> Vec<String> {
        tar::Archive::new(archive)
            .entries()
            .unwrap()
            .map(|entry| entry.unwrap().path().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    /// The same directories pack to the same stamp, which is how a machine that has them is
    /// not sent them again; hidden directories stay behind, as the loader passes over them.
    #[test]
    fn the_same_directories_pack_to_the_same_stamp() {
        let root = scratch("stamp");
        write(&root.join("mine/widget/manifest.toml"), "id = \"widget\"\n");
        write(&root.join("mine/widget/hooks/report.sh"), "#!/bin/sh\n");
        write(&root.join("mine/.hidden/manifest.toml"), "id = \"hidden\"\n");
        let first = pack_harnesses(&root.join("mine")).unwrap();
        let second = pack_harnesses(&root.join("mine")).unwrap();
        assert_eq!(first.stamp, second.stamp);
        assert_eq!(first.directories, ["widget"]);
        assert_eq!(
            names(&first.archive),
            ["widget", "widget/hooks", "widget/hooks/report.sh", "widget/manifest.toml"]
        );
        write(&root.join("mine/widget/manifest.toml"), "id = \"widget\"\nversion = \"2\"\n");
        assert_ne!(pack_harnesses(&root.join("mine")).unwrap().stamp, first.stamp);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A link to a file inside the directory goes as that file; one leading out of it keeps the
    /// whole directory here, since following it would send a file the directory never held.
    #[test]
    fn a_link_out_of_a_harness_directory_keeps_the_directory_here() {
        let root = scratch("links");
        write(&root.join("secret"), "a private key");
        write(&root.join("mine/inside/manifest.toml"), "id = \"inside\"\n");
        write(&root.join("mine/inside/real.sh"), "#!/bin/sh\n");
        symlink("real.sh", root.join("mine/inside/alias.sh")).unwrap();
        write(&root.join("mine/escaping/manifest.toml"), "id = \"escaping\"\n");
        symlink(root.join("secret"), root.join("mine/escaping/key")).unwrap();
        write(&root.join("mine/dangling/manifest.toml"), "id = \"dangling\"\n");
        symlink(root.join("gone"), root.join("mine/dangling/nothing")).unwrap();
        write(&root.join("mine/looping/manifest.toml"), "id = \"looping\"\n");
        symlink(".", root.join("mine/looping/again")).unwrap();

        let packed = pack_harnesses(&root.join("mine")).unwrap();
        assert_eq!(packed.directories, ["inside"]);
        let mut archive = tar::Archive::new(packed.archive.as_slice());
        let alias = archive
            .entries()
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.path().unwrap().ends_with("alias.sh"))
            .expect("the link inside goes, as the file it leads to");
        assert_eq!(alias.header().entry_type(), tar::EntryType::Regular);
        assert!(!names(&packed.archive).iter().any(|name| name.contains("secret")));

        let problems: Vec<(String, String)> = packed
            .left_out
            .iter()
            .map(|left| {
                (left.directory.file_name().unwrap().to_string_lossy().into(), left.problem.clone())
            })
            .collect();
        let problem = |name: &str| &problems.iter().find(|(left, _)| left == name).unwrap().1;
        assert!(problem("escaping").contains("key is a link leading outside"), "{problems:?}");
        assert!(problem("dangling").contains("nothing is a link to nothing"), "{problems:?}");
        assert!(problem("looping").contains("again is a link to a directory"), "{problems:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A directory linked in whole, as dotfiles often do, goes under its own name with what its
    /// target holds.
    #[test]
    fn a_harness_directory_that_is_itself_a_link_goes_under_its_name() {
        let root = scratch("linked-whole");
        write(&root.join("dotfiles/widget/manifest.toml"), "id = \"widget\"\n");
        std::fs::create_dir_all(root.join("mine")).unwrap();
        symlink(root.join("dotfiles/widget"), root.join("mine/widget")).unwrap();
        let packed = pack_harnesses(&root.join("mine")).unwrap();
        assert_eq!(packed.directories, ["widget"]);
        assert_eq!(names(&packed.archive), ["widget", "widget/manifest.toml"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_harness_directory_past_the_caps_stays_here() {
        let root = scratch("caps");
        for at in 0..=DIRECTORY_ENTRIES {
            write(&root.join(format!("mine/many/f{at:04}")), "");
        }
        let big = vec![b'x'; usize::try_from(DIRECTORY_BYTES).unwrap() + 1];
        std::fs::create_dir_all(root.join("mine/large")).unwrap();
        std::fs::write(root.join("mine/large/blob"), big).unwrap();
        write(&root.join("mine/small/manifest.toml"), "id = \"small\"\n");
        let packed = pack_harnesses(&root.join("mine")).unwrap();
        assert_eq!(packed.directories, ["small"]);
        let problems: Vec<&str> =
            packed.left_out.iter().map(|left| left.problem.as_str()).collect();
        assert!(
            problems.iter().any(|problem| problem.contains("more than 256 files and directories")),
            "{problems:?}"
        );
        assert!(problems.iter().any(|problem| problem.contains("more than 4 MiB")), "{problems:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The far machine gets what is here, executables still executable, beside its own
    /// directory under the same id, which is left exactly as it was; a directory removed here
    /// goes from there at the next sync; and turning the sync off removes what it put there.
    #[test]
    fn a_sync_mirrors_the_directories_and_never_touches_the_machine_s_own() {
        let root = scratch("sync");
        let home = root.join("far/.muster");
        let installed = installed_in(&home);
        write(&home.join("harnesses/widget/manifest.toml"), "id = \"widget\" # the far one's\n");
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\"\n");
        write(&root.join("near/gadget/manifest.toml"), "id = \"gadget\"\n");
        write(&root.join("near/gadget/hook.sh"), "#!/bin/sh\n");
        std::fs::set_permissions(
            root.join("near/gadget/hook.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let near = root.join("near");
        let synced = home.join("synced/harnesses");

        let first = sync_harnesses(&Here, &installed, Some(&near)).unwrap();
        assert_eq!(
            first,
            Synced::Copied {
                directories: vec!["gadget".into(), "widget".into()],
                left_out: Vec::new()
            }
        );
        assert_eq!(
            std::fs::read_to_string(synced.join("widget/manifest.toml")).unwrap(),
            "id = \"widget\"\n"
        );
        let mode = std::fs::metadata(synced.join("gadget/hook.sh")).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111, "the hook stays executable: {mode:o}");
        assert_eq!(
            std::fs::read_to_string(home.join("harnesses/widget/manifest.toml")).unwrap(),
            "id = \"widget\" # the far one's\n",
            "the machine's own directory is untouched"
        );

        assert_eq!(
            sync_harnesses(&Here, &installed, Some(&near)).unwrap(),
            Synced::Unchanged { left_out: Vec::new() }
        );

        std::fs::remove_dir_all(near.join("gadget")).unwrap();
        let second = sync_harnesses(&Here, &installed, Some(&near)).unwrap();
        assert!(matches!(second, Synced::Copied { .. }), "{second:?}");
        assert!(!synced.join("gadget").exists(), "a directory removed here is removed there");
        assert!(synced.join("widget/manifest.toml").is_file());
        assert_eq!(in_use_and_beside(&home), 1, "the replaced copy and no staging is left");

        assert_eq!(sync_harnesses(&Here, &installed, None).unwrap(), Synced::Removed);
        assert!(!synced.exists());
        assert!(entries(&home.join("synced")).is_empty(), "the link and its copy are both gone");
        assert!(home.join("harnesses/widget/manifest.toml").is_file());
        assert_eq!(sync_harnesses(&Here, &installed, None).unwrap(), Synced::Nothing);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A directory at the synced path that no sync made is not removed by turning syncing off.
    #[test]
    fn turning_the_sync_off_leaves_a_directory_no_sync_made() {
        let root = scratch("not-ours");
        let home = root.join("far/.muster");
        write(&home.join("synced/harnesses/widget/manifest.toml"), "id = \"widget\"\n");
        assert_eq!(sync_harnesses(&Here, &installed_in(&home), None).unwrap(), Synced::Nothing);
        assert!(home.join("synced/harnesses/widget/manifest.toml").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file only its owner may read here stays so there, and a directory keeps its bits, made
    /// writable by its owner so that the next sync can replace it.
    #[test]
    fn a_sync_keeps_each_file_s_permissions() {
        let root = scratch("modes");
        let home = root.join("far/.muster");
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\"\n");
        write(&root.join("near/widget/private/token"), "secret");
        let set = |path: &str, mode: u32| {
            std::fs::set_permissions(root.join(path), std::fs::Permissions::from_mode(mode))
                .unwrap();
        };
        set("near/widget/private/token", 0o600);
        set("near/widget/private", 0o500);
        let installed = installed_in(&home);
        let synced = home.join("synced/harnesses/widget");
        sync_harnesses(&Here, &installed, Some(&root.join("near"))).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&synced.join("private/token")), 0o600);
        assert_eq!(mode(&synced.join("private")), 0o700);
        assert_eq!(mode(&home.join("synced/harnesses")), 0o700, "the copy is its owner's alone");

        write(&root.join("near/widget/manifest.toml"), "id = \"widget\" # edited\n");
        let resynced = sync_harnesses(&Here, &installed, Some(&root.join("near"))).unwrap();
        assert!(matches!(resynced, Synced::Copied { .. }), "{resynced:?}");
        set("near/widget/private", 0o700);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The synced path is replaced only when a sync made what is there. A link put there, even
    /// through a link further up, can lead to the machine's own harness directories, so a sync
    /// that finds one copies nothing and leaves everything as it was.
    #[test]
    fn a_sync_never_replaces_what_no_sync_made() {
        let root = scratch("not-made");
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\"\n");
        let own = |home: &Path| home.join("harnesses/widget/manifest.toml");

        let linked = root.join("linked/.muster");
        write(&own(&linked), "id = \"widget\" # its own\n");
        std::fs::create_dir_all(linked.join("synced")).unwrap();
        symlink(linked.join("harnesses"), linked.join("synced/harnesses")).unwrap();

        let aliased = root.join("aliased/.muster");
        write(&own(&aliased), "id = \"widget\" # its own\n");
        symlink(&aliased, aliased.join("synced")).unwrap();

        let unstamped = root.join("unstamped/.muster");
        write(&own(&unstamped), "id = \"widget\" # its own\n");
        write(
            &unstamped.join("synced/harnesses/widget/manifest.toml"),
            "id = \"widget\" # put here\n",
        );

        // A plain directory is never the sync's, even holding a stamp.
        let stamped = root.join("stamped/.muster");
        write(&own(&stamped), "id = \"widget\" # its own\n");
        write(&stamped.join("synced/harnesses/widget/manifest.toml"), "id = \"widget\"\n");
        write(&stamped.join("synced/harnesses").join(STAMP), "abc");

        // A link named as the sync names its directories, to one without a stamp.
        let named = root.join("named/.muster");
        write(&own(&named), "id = \"widget\" # its own\n");
        write(&named.join("synced/harnesses.1.abc/widget/manifest.toml"), "id = \"widget\"\n");
        symlink("harnesses.1.abc", named.join("synced/harnesses")).unwrap();

        for (home, said) in [
            (&linked, "is a link"),
            (&aliased, "is a link"),
            (&unstamped, "no sync made it"),
            (&stamped, "no sync made it"),
            (&named, "no sync made it"),
        ] {
            let refused =
                sync_harnesses(&Here, &installed_in(home), Some(&root.join("near"))).unwrap_err();
            assert!(refused.contains(said), "{refused}");
            assert_eq!(std::fs::read_to_string(own(home)).unwrap(), "id = \"widget\" # its own\n");
            assert_eq!(sync_harnesses(&Here, &installed_in(home), None).unwrap(), Synced::Nothing);
            assert!(own(home).is_file());
        }

        // With nothing at the machine's own path yet, a parent that is a link still keeps the
        // first sync from creating it there.
        let empty = root.join("empty/.muster");
        std::fs::create_dir_all(&empty).unwrap();
        symlink(&empty, empty.join("synced")).unwrap();
        let refused =
            sync_harnesses(&Here, &installed_in(&empty), Some(&root.join("near"))).unwrap_err();
        assert!(refused.contains("is a link"), "{refused}");
        assert!(!empty.join("harnesses").exists(), "nothing was made at the machine's own path");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A replacement that fails, or is killed, at the rename leaves the last copy in use, whole,
    /// and the next sync replaces it and clears what the interrupted one left.
    #[test]
    fn an_interrupted_replacement_keeps_the_last_copy() {
        let root = scratch("interrupted");
        let home = root.join("far/.muster");
        let installed = installed_in(&home);
        let near = root.join("near");
        let manifest = home.join("synced/harnesses/widget/manifest.toml");
        write(&near.join("widget/manifest.toml"), "id = \"widget\" # first\n");
        sync_harnesses(&Here, &installed, Some(&near)).unwrap();
        write(&near.join("widget/manifest.toml"), "id = \"widget\" # second\n");

        let fakes = root.join("fakes");
        for (name, body) in [("failing", "exit 1"), ("killed", "kill -9 $PPID")] {
            write(&fakes.join(name).join("mv"), &format!("#!/bin/sh\n{body}\n"));
            std::fs::set_permissions(
                fakes.join(name).join("mv"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            let failed =
                sync_harnesses(&PathFirst(fakes.join(name)), &installed, Some(&near)).unwrap_err();
            assert!(failed.contains("detects with whatever it had"), "{name}: {failed}");
            assert_eq!(
                std::fs::read_to_string(&manifest).unwrap(),
                "id = \"widget\" # first\n",
                "{name}: the last copy is in use"
            );
        }
        assert_eq!(in_use_and_beside(&home), 3, "the killed sync left its directory and link");

        let synced = sync_harnesses(&Here, &installed, Some(&near)).unwrap();
        assert!(matches!(synced, Synced::Copied { .. }), "{synced:?}");
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), "id = \"widget\" # second\n");
        assert_eq!(in_use_and_beside(&home), 1, "what the killed sync left is gone");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An archive that ends early is never put in use.
    #[test]
    fn a_broken_archive_keeps_the_last_copy() {
        let root = scratch("broken");
        let home = root.join("far/.muster");
        let installed = installed_in(&home);
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\" # first\n");
        sync_harnesses(&Here, &installed, Some(&root.join("near"))).unwrap();
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\" # second\n");
        let packed = pack_harnesses(&root.join("near")).unwrap();
        let there = synced_there(&installed, &HARNESSES);
        let broken = &packed.archive[..packed.archive.len() / 3];
        assert!(Here.shell_on(&sync_script(&there, &packed.stamp), broken).is_err());
        assert_eq!(
            std::fs::read_to_string(there.join("widget/manifest.toml")).unwrap(),
            "id = \"widget\" # first\n"
        );
        assert_eq!(in_use_and_beside(&home), 1, "the unpacked part is cleared");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A directory another sync is still writing is not cleared as a leftover.
    #[test]
    fn a_running_sync_s_directory_is_left_alone() {
        let root = scratch("running");
        let home = root.join("far/.muster");
        let running = home.join(format!("synced/harnesses.{}.abc", std::process::id()));
        write(&running.join("widget/manifest.toml"), "id = \"widget\"\n");
        write(&running.join(MADE), &format!("harnesses.{}.abc", std::process::id()));
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\"\n");
        sync_harnesses(&Here, &installed_in(&home), Some(&root.join("near"))).unwrap();
        assert!(running.join("widget/manifest.toml").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A directory named as a sync names its own, with no mark a sync made it, is a person's,
    /// and a sync leaves it whatever pid its name holds.
    #[test]
    fn a_directory_no_sync_made_is_left_alone() {
        let root = scratch("backup-beside");
        let home = root.join("far/.muster");
        let backup = home.join("synced/harnesses.99999999.saved");
        write(&backup.join("widget/manifest.toml"), "id = \"widget\" # kept\n");
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\"\n");
        let installed = installed_in(&home);
        sync_harnesses(&Here, &installed, Some(&root.join("near"))).unwrap();
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\" # changed\n");
        sync_harnesses(&Here, &installed, Some(&root.join("near"))).unwrap();
        assert!(backup.join("widget/manifest.toml").is_file(), "the backup is kept");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A copy of a sync's directory under another name, as `cp -R` makes a backup, carries the
    /// marker along, and is still not the sync's to clear.
    #[test]
    fn a_copy_of_a_sync_s_directory_is_left_alone() {
        let root = scratch("copied-beside");
        let home = root.join("far/.muster");
        let copy = home.join("synced/harnesses.99999999.abc.backup");
        write(&copy.join("widget/manifest.toml"), "id = \"widget\" # kept\n");
        write(&copy.join(MADE), "harnesses.99999999.abc");
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\"\n");
        sync_harnesses(&Here, &installed_in(&home), Some(&root.join("near"))).unwrap();
        assert!(copy.join("widget/manifest.toml").is_file(), "the copy is kept");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Another sync that finishes while this one runs leaves the path naming its directory, and
    /// this one, failing after, must not have cleared that directory as a leftover: it reads where
    /// the path leads as it clears, not as it started.
    #[test]
    fn a_sync_that_finished_meanwhile_keeps_its_copy_in_use() {
        let root = scratch("overtaken");
        let home = root.join("far/.muster");
        let installed = installed_in(&home);
        let near = root.join("near");
        write(&near.join("widget/manifest.toml"), "id = \"widget\" # first\n");
        sync_harnesses(&Here, &installed, Some(&near)).unwrap();
        write(&near.join("widget/manifest.toml"), "id = \"widget\" # second\n");

        // The other sync publishes from inside this one's read of the stamp, after this one has
        // read where the path led: it copies the copy in use into a directory of its own, under a
        // pid that has gone, points the path at it and removes the one before. This sync's `mv`
        // then fails.
        let fakes = root.join("fakes");
        let flag = root.join("published");
        let rename = if cfg!(target_os = "linux") { "-T" } else { "-h" };
        let cat = format!(
            "#!/bin/sh
/bin/cat \"$@\"\nif [ ! -e '{flag}' ]; then : > '{flag}'\n\
             p='{p}'; old=$(/usr/bin/readlink \"$p/harnesses\")\n\
             /bin/cp -R \"$p/$old\" \"$p/harnesses.99999999.other\"\n\
             printf %s harnesses.99999999.other > \"$p/harnesses.99999999.other/{made}\"\n\
             /bin/ln -s harnesses.99999999.other \"$p/other.link\"\n\
             /bin/mv {rename} \"$p/other.link\" \"$p/harnesses\"\n\
             /bin/rm -rf \"$p/$old\"\nfi\n",
            flag = flag.display(),
            p = home.join("synced").display(),
            made = MADE,
        );
        for (name, body) in [("cat", cat.as_str()), ("mv", "#!/bin/sh\nexit 1\n")] {
            write(&fakes.join(name), body);
            std::fs::set_permissions(fakes.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        assert!(sync_harnesses(&PathFirst(fakes), &installed, Some(&near)).is_err());
        assert!(flag.exists(), "the other sync ran");
        assert_eq!(
            std::fs::read_to_string(home.join("synced/harnesses/widget/manifest.toml")).unwrap(),
            "id = \"widget\" # first\n",
            "the other sync's copy is in use"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One sync's archive never holds more than its cap, measured as written: the directory that
    /// would take it over stays behind whole.
    #[test]
    fn one_sync_stays_within_its_bytes() {
        let root = scratch("total");
        let near = DIRECTORY_BYTES - 64 * 1024;
        for name in ["a", "b", "c", "d", "e"] {
            std::fs::create_dir_all(root.join(format!("mine/{name}"))).unwrap();
            let blob = vec![b'x'; usize::try_from(near).unwrap()];
            std::fs::write(root.join(format!("mine/{name}/blob")), blob).unwrap();
        }
        let packed = pack_harnesses(&root.join("mine")).unwrap();
        assert_eq!(packed.directories, ["a", "b", "c", "d"]);
        assert!(packed.archive.len() as u64 <= SYNC_BYTES, "{}", packed.archive.len());
        let left: Vec<_> = packed.left_out.iter().map(|left| left.directory.clone()).collect();
        assert_eq!(left, [root.join("mine/e")]);
        assert_eq!(names(&packed.archive).len(), 8, "nothing of e is in the archive");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Empty directories count toward a harness directory's entries.
    #[test]
    fn directories_count_toward_the_entries() {
        let root = scratch("entries");
        for at in 0..=DIRECTORY_ENTRIES {
            std::fs::create_dir_all(root.join(format!("mine/hollow/d{at:04}"))).unwrap();
        }
        let packed = pack_harnesses(&root.join("mine")).unwrap();
        assert!(packed.directories.is_empty(), "{:?}", packed.directories);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A directory left out is reported whenever a sync runs, not only when the far machine's
    /// copy changes.
    #[test]
    fn an_unchanged_sync_still_says_what_stayed_behind() {
        let root = scratch("unchanged-left");
        let home = root.join("far/.muster");
        write(&root.join("near/widget/manifest.toml"), "id = \"widget\"\n");
        write(&root.join("near/escaping/manifest.toml"), "id = \"escaping\"\n");
        write(&root.join("secret"), "x");
        symlink(root.join("secret"), root.join("near/escaping/key")).unwrap();
        let installed = installed_in(&home);
        sync_harnesses(&Here, &installed, Some(&root.join("near"))).unwrap();
        let Synced::Unchanged { left_out } =
            sync_harnesses(&Here, &installed, Some(&root.join("near"))).unwrap()
        else {
            panic!("the second sync changes nothing");
        };
        assert_eq!(left_out.len(), 1, "{left_out:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A package's harness directories go with its record, under its name, into the synced
    /// packages directory, a link to a file the package shares among them as that file; its
    /// plugins and themes stay here, and with no package left the copy there goes.
    #[test]
    fn packages_send_their_harness_directories_and_record_only() {
        let root = scratch("packages");
        let installed = root.join("near/packages/widgets");
        write(
            &installed.join(muster_core::packages::RECORD),
            "name = \"widgets\"\nsource = \"s\"\ncommit = \"c\"\n",
        );
        write(&installed.join("harnesses/widget/manifest.toml"), "id = \"widget\"\n");
        write(&installed.join("shared/report.sh"), "exit 0\n");
        symlink("../../shared/report.sh", installed.join("harnesses/widget/report.sh")).unwrap();
        write(&installed.join("plugins/greeter/init.lua"), "print('hi')\n");
        write(&installed.join("themes/evening.toml"), "");
        let themes_only = root.join("near/packages/paint");
        write(
            &themes_only.join(muster_core::packages::RECORD),
            "name = \"paint\"\nsource = \"s\"\ncommit = \"c\"\n",
        );
        write(&themes_only.join("themes/dawn.toml"), "");

        let home = root.join("far");
        let far = installed_in(&home);
        let packages = root.join("near/packages");
        let synced = sync_packages(&Here, &far, Some(&packages)).unwrap();
        assert!(matches!(synced, Synced::Copied { .. }), "{synced:?}");
        let there = synced_there(&far, &PACKAGES);
        assert!(there.join("widgets/harnesses/widget/manifest.toml").is_file());
        assert_eq!(
            std::fs::read_to_string(there.join("widgets/harnesses/widget/report.sh")).unwrap(),
            "exit 0\n"
        );
        assert!(!there.join("widgets/shared").exists());
        assert!(there.join("widgets").join(muster_core::packages::RECORD).is_file());
        assert!(!there.join("widgets/plugins").exists());
        assert!(!there.join("paint").exists());
        assert_eq!(muster_core::packages::installed(&there).len(), 1);

        std::fs::remove_dir_all(&installed).unwrap();
        assert_eq!(sync_packages(&Here, &far, Some(&packages)).unwrap(), Synced::Removed);
        assert!(!there.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A package whose name has a namespace goes under the same directory name it has here, so
    /// the far machine finds it as an install.
    #[test]
    fn a_namespaced_package_is_synced_under_its_directory_name() {
        let root = scratch("namespaced");
        let installed = root.join("near/packages/alice.widgets");
        write(
            &installed.join(muster_core::packages::RECORD),
            "name = \"alice/widgets\"\nsource = \"s\"\ncommit = \"c\"\n",
        );
        write(&installed.join("harnesses/widget/manifest.toml"), "id = \"widget\"\n");

        let far = installed_in(&root.join("far"));
        let synced = sync_packages(&Here, &far, Some(&root.join("near/packages"))).unwrap();
        assert!(matches!(synced, Synced::Copied { .. }), "{synced:?}");
        let there = synced_there(&far, &PACKAGES);
        assert!(there.join("alice.widgets/harnesses/widget/manifest.toml").is_file());
        let found = muster_core::packages::installed(&there);
        assert_eq!(
            found.iter().map(|found| found.record.name.as_str()).collect::<Vec<_>>(),
            ["alice/widgets"]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A path a sync names is quoted for the far shell, whatever is in it.
    #[test]
    fn the_scripts_quote_the_far_path() {
        let there = Path::new("/home/o'neil/.muster/synced/harnesses");
        assert!(sync_script(there, "abc").contains(&quoted(&there.to_string_lossy())));
        assert!(remove_script(there).contains(&quoted(&there.to_string_lossy())));
    }
}
