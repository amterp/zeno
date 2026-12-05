//! Which compaction thresholds apply to one pane, as its daemon reports them.
//!
//! Two thresholds, each a percent of an agent's context: past `compact_at` the `compaction`
//! plugin compacts it, and past `nudge_at` the plugin tells it to compact itself. They are that
//! plugin's settings, set for every agent, a harness, a directory or one pane, and the most
//! specific answer wins, each key on its own; the daemon publishes what each pane's came to and
//! where it came from.

use std::path::{Path, PathBuf};

/// Where a pane's answer for one threshold came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Nothing sets it.
    Unset,
    Root,
    /// The harness's name.
    Harness(String),
    /// The block's path, as the file wrote it.
    Directory(String),
    Pane,
}

/// One threshold as it applies to one pane: the percent, or none for off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub percent: Option<u8>,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    pub compact_at: Resolved,
    pub nudge_at: Resolved,
}

/// What applies to one pane, as its daemon worked it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub effective: Effective,
    pub nudge_withheld: Option<Withheld>,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Source::Unset => "unset",
            Source::Root => "root",
            Source::Harness(_) => "harness",
            Source::Directory(_) => "directory",
            Source::Pane => "pane",
        }
    }

    /// The harness's name or the directory's path, for those two.
    pub fn from(&self) -> Option<&str> {
        match self {
            Source::Harness(from) | Source::Directory(from) => Some(from),
            Source::Unset | Source::Root | Source::Pane => None,
        }
    }
}

impl Withheld {
    pub fn as_str(self) -> &'static str {
        match self {
            Withheld::AtOrAboveCompactAt => "at_or_above_compact_at",
            Withheld::HarnessCannotCompact => "harness_cannot_compact",
        }
    }
}

/// Why a pane with a nudge threshold is never nudged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withheld {
    /// The nudge would arrive with the compaction or after it.
    AtOrAboveCompactAt,
    /// The nudge tells an agent to compact itself, and this harness gives no way to.
    HarnessCannotCompact,
}

/// Whether a `[[directory]]` may have `path`: absolute, or under `~`. A pane's directory is
/// absolute, so nothing else could be compared with it, and an empty path would hold every pane.
pub fn is_directory_path(path: &str) -> bool {
    path.starts_with('/') || path == "~" || path.starts_with("~/")
}

impl Effective {
    /// Why this pane's nudge will never be sent, if it has one and it will not. `compacts` is
    /// whether the pane's harness gives Muster a way to compact it.
    pub fn nudge_withheld(&self, compacts: bool) -> Option<Withheld> {
        let nudge_at = self.nudge_at.percent?;
        if !compacts {
            return Some(Withheld::HarnessCannotCompact);
        }
        self.compact_at
            .percent
            .is_some_and(|compact_at| nudge_at >= compact_at)
            .then_some(Withheld::AtOrAboveCompactAt)
    }
}

/// A `[[directory]]` path with a leading `~` replaced by `home`.
pub fn expanded(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_path_is_absolute_or_under_home() {
        for path in ["/", "/srv/work", "~", "~/src"] {
            assert!(is_directory_path(path), "{path}");
        }
        for path in ["", "src/muster", "~alex", "./x"] {
            assert!(!is_directory_path(path), "{path:?}");
        }
    }

    #[test]
    fn a_home_path_is_expanded_under_the_machines_home() {
        let home = Path::new("/Users/somebody");
        assert_eq!(expanded("~", home), PathBuf::from("/Users/somebody"));
        assert_eq!(expanded("~/src", home), PathBuf::from("/Users/somebody/src"));
        assert_eq!(expanded("/srv", home), PathBuf::from("/srv"));
    }

    #[test]
    fn a_nudge_is_withheld_at_or_above_the_compaction_and_from_a_harness_that_cannot_compact() {
        let effective = |compact_at, nudge_at| Effective {
            compact_at: Resolved { percent: compact_at, source: Source::Root },
            nudge_at: Resolved { percent: nudge_at, source: Source::Root },
        };
        assert_eq!(effective(Some(85), Some(60)).nudge_withheld(true), None);
        assert_eq!(effective(None, Some(60)).nudge_withheld(true), None);
        assert_eq!(effective(Some(85), None).nudge_withheld(false), None, "no nudge to withhold");
        assert_eq!(
            effective(Some(85), Some(85)).nudge_withheld(true),
            Some(Withheld::AtOrAboveCompactAt)
        );
        assert_eq!(
            effective(Some(85), Some(60)).nudge_withheld(false),
            Some(Withheld::HarnessCannotCompact)
        );
    }
}
