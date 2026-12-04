//! What a directory holds, read so that nothing outside it comes along.
//!
//! A harness directory or a package may be copied from someone else, so a link inside one is
//! followed only to a file inside the same directory: a link out of it could otherwise carry any
//! file this machine holds to another machine, or into what Muster loads. A link to a directory
//! is not followed either, since one can loop.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// One file or directory, by its path inside the directory read, with its permission bits. A
/// directory is always its owner's to write, so whatever copies it can later remove what it
/// holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Directory { path: PathBuf, mode: u32 },
    File { path: PathBuf, bytes: Vec<u8>, mode: u32 },
}

/// How much one directory may hold, and how a refusal names what was being done.
#[derive(Debug, Clone, Copy)]
pub struct Rules {
    pub entries: usize,
    pub bytes: u64,
    /// Ends a refusal for size: "the most one harness directory may sync".
    pub most: &'static str,
    /// Ends a refusal for a link leading out: "a sync sends nothing from outside a harness
    /// directory".
    pub outside: &'static str,
}

/// Every file and directory inside `directory`, itself first with an empty path, in name order,
/// or why it cannot be taken whole.
pub fn gather(directory: &Path, rules: &Rules) -> Result<Vec<Entry>, String> {
    gather_within(directory, directory, rules)
}

/// [`gather`], with links in `directory` followed to any file inside `bound`, a directory holding
/// it: a package's harness directory may link a file the package shares between several.
pub fn gather_within(directory: &Path, bound: &Path, rules: &Rules) -> Result<Vec<Entry>, String> {
    let resolve = |path: &Path| {
        path.canonicalize().map_err(|error| format!("the directory could not be resolved: {error}"))
    };
    let (start, inside) = (resolve(directory)?, resolve(bound)?);
    let mode = std::fs::metadata(&start)
        .map_err(|error| unreadable(Path::new(""), &error))?
        .permissions()
        .mode();
    let mut walk = Walk { inside: &inside, rules, entries: Vec::new(), bytes: 0 };
    walk.entries.push(Entry::Directory { path: PathBuf::new(), mode: directory_mode(mode) });
    walk.directory(&start, Path::new(""))?;
    Ok(walk.entries)
}

struct Walk<'a> {
    /// The directory links may lead into, resolved: nothing a link leads to outside it is taken.
    inside: &'a Path,
    rules: &'a Rules,
    entries: Vec<Entry>,
    bytes: u64,
}

impl Walk<'_> {
    /// Adds what the directory at `at`, which is `relative` inside the one read, holds.
    fn directory(&mut self, at: &Path, relative: &Path) -> Result<(), String> {
        let mut listed: Vec<_> = std::fs::read_dir(at)
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|error| unreadable(relative, &error))?;
        listed.sort_by_key(std::fs::DirEntry::file_name);
        for found in listed {
            let path = relative.join(found.file_name());
            let kind = found.file_type().map_err(|error| unreadable(&path, &error))?;
            let file = if kind.is_dir() {
                let mode = found.metadata().map_err(|error| unreadable(&path, &error))?;
                let mode = directory_mode(mode.permissions().mode());
                self.add(Entry::Directory { path: path.clone(), mode })?;
                self.directory(&found.path(), &path)?;
                continue;
            } else if kind.is_symlink() {
                self.linked_file(&found.path(), &path)?
            } else if kind.is_file() {
                found.path()
            } else {
                return Err(format!(
                    "{} is neither a file nor a directory, and only those are taken",
                    path.display()
                ));
            };
            self.file(&file, path)?;
        }
        Ok(())
    }

    /// Adds the file at `file` as `path`. Its size is checked before it is read, so a build
    /// left in a directory is refused without being read into memory.
    fn file(&mut self, file: &Path, path: PathBuf) -> Result<(), String> {
        let metadata = std::fs::metadata(file).map_err(|error| unreadable(&path, &error))?;
        self.within_bytes(metadata.len())?;
        let bytes = std::fs::read(file).map_err(|error| unreadable(&path, &error))?;
        self.within_bytes(bytes.len() as u64)?;
        self.bytes += bytes.len() as u64;
        self.add(Entry::File { path, bytes, mode: metadata.permissions().mode() & 0o777 })
    }

    fn within_bytes(&self, more: u64) -> Result<(), String> {
        if self.bytes + more > self.rules.bytes {
            return Err(format!(
                "it holds more than {} MiB, {}",
                self.rules.bytes / 1024 / 1024,
                self.rules.most
            ));
        }
        Ok(())
    }

    /// Adds `entry`, unless the directory then holds more entries than the rules allow; the
    /// directory itself is not counted.
    fn add(&mut self, entry: Entry) -> Result<(), String> {
        self.entries.push(entry);
        if self.entries.len() - 1 > self.rules.entries {
            return Err(format!(
                "it holds more than {} files and directories, {}",
                self.rules.entries, self.rules.most
            ));
        }
        Ok(())
    }

    /// The file the link at `link` leads to, when that is a file inside the directory read.
    fn linked_file(&self, link: &Path, relative: &Path) -> Result<PathBuf, String> {
        let target = link.canonicalize().map_err(|error| {
            format!("{} is a link to nothing that can be read ({error})", relative.display())
        })?;
        if !target.starts_with(self.inside) {
            return Err(format!(
                "{} is a link leading outside the directory, to {}, and {}. Copy the file into \
                 the directory in its place",
                relative.display(),
                target.display(),
                self.rules.outside
            ));
        }
        if !target.is_file() {
            return Err(format!(
                "{} is a link to a directory, which is not followed. Make it a directory of its \
                 own",
                relative.display()
            ));
        }
        Ok(target)
    }
}

fn directory_mode(mode: u32) -> u32 {
    mode & 0o777 | 0o700
}

fn unreadable(relative: &Path, error: &io::Error) -> String {
    if relative.as_os_str().is_empty() {
        format!("the directory could not be read: {error}")
    } else {
        format!("{} could not be read: {error}", relative.display())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    const RULES: Rules = Rules {
        entries: 4,
        bytes: 64,
        most: "the most a test allows",
        outside: "a test refuses it",
    };

    fn scratch(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("muster-contained-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn paths(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::Directory { path, .. } | Entry::File { path, .. } => {
                    path.display().to_string()
                }
            })
            .collect()
    }

    /// A link to a file inside comes as that file; the rules' words end each refusal.
    #[test]
    fn a_link_inside_is_taken_as_its_file_and_one_leading_out_refuses_the_directory() {
        let root = scratch("links");
        std::fs::create_dir_all(root.join("dir/sub")).unwrap();
        std::fs::write(root.join("dir/sub/real"), "x").unwrap();
        symlink("sub/real", root.join("dir/alias")).unwrap();
        let entries = gather(&root.join("dir"), &RULES).unwrap();
        assert_eq!(paths(&entries), ["", "alias", "sub", "sub/real"]);

        std::fs::write(root.join("secret"), "key").unwrap();
        symlink(root.join("secret"), root.join("dir/key")).unwrap();
        let refused = gather(&root.join("dir"), &RULES).unwrap_err();
        assert!(refused.contains("key is a link leading outside"), "{refused}");
        assert!(refused.contains("a test refuses it"), "{refused}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_rules_cap_entries_and_bytes() {
        let root = scratch("caps");
        std::fs::create_dir_all(root.join("many")).unwrap();
        for at in 0..5 {
            std::fs::write(root.join(format!("many/f{at}")), "").unwrap();
        }
        let refused = gather(&root.join("many"), &RULES).unwrap_err();
        assert!(
            refused.contains("more than 4 files and directories, the most a test"),
            "{refused}"
        );
        std::fs::create_dir_all(root.join("large")).unwrap();
        std::fs::write(root.join("large/blob"), vec![b'x'; 65]).unwrap();
        let refused = gather(&root.join("large"), &RULES).unwrap_err();
        assert!(refused.contains("more than 0 MiB, the most a test allows"), "{refused}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
