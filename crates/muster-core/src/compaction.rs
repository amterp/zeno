//! Which compaction thresholds apply to one pane, as its daemon reports them.
//!
//! Two thresholds: past `compact_at` the `compaction` plugin compacts an agent's context, and
//! past `nudge_at` the plugin tells it to compact itself. Each is set as a percent of the whole
//! context window, as a count of tokens (`compact_at_tokens`, `nudge_at_tokens`), or both, and
//! fires on whichever its context reaches first. They are that plugin's settings, set for every
//! agent, a harness, a directory or one pane, and the most specific answer wins, each key on its
//! own; the daemon publishes what each pane's came to and where it came from.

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

/// One threshold key as it applies to one pane: a percent or a count of tokens, or none for off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved<V = u8> {
    pub value: Option<V>,
    pub source: Source,
}

impl<V> Resolved<V> {
    pub fn unset() -> Self {
        Resolved { value: None, source: Source::Unset }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    pub compact_at: Resolved,
    pub nudge_at: Resolved,
    pub compact_at_tokens: Resolved<u64>,
    pub nudge_at_tokens: Resolved<u64>,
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
    /// whether the pane's harness gives Muster a way to compact it. A nudge comes too late only
    /// when each key it has is at or above the compaction's key in the same unit: a percent and
    /// a count of tokens cannot be compared without the window, which can change.
    pub fn nudge_withheld(&self, compacts: bool) -> Option<Withheld> {
        let (percent, tokens) = (self.nudge_at.value, self.nudge_at_tokens.value);
        if percent.is_none() && tokens.is_none() {
            return None;
        }
        if !compacts {
            return Some(Withheld::HarnessCannotCompact);
        }
        let too_late = |nudge: Option<u64>, compact: Option<u64>| match (nudge, compact) {
            (None, _) => true,
            (Some(nudge), Some(compact)) => nudge >= compact,
            (Some(_), None) => false,
        };
        (too_late(percent.map(u64::from), self.compact_at.value.map(u64::from))
            && too_late(tokens, self.compact_at_tokens.value))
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
            compact_at: Resolved { value: compact_at, source: Source::Root },
            nudge_at: Resolved { value: nudge_at, source: Source::Root },
            compact_at_tokens: Resolved::unset(),
            nudge_at_tokens: Resolved::unset(),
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

    #[test]
    fn a_nudge_is_withheld_only_by_a_compaction_in_the_same_unit() {
        let effective =
            |compact: (Option<u8>, Option<u64>), nudge: (Option<u8>, Option<u64>)| Effective {
                compact_at: Resolved { value: compact.0, source: Source::Root },
                nudge_at: Resolved { value: nudge.0, source: Source::Root },
                compact_at_tokens: Resolved { value: compact.1, source: Source::Root },
                nudge_at_tokens: Resolved { value: nudge.1, source: Source::Root },
            };
        let late = Some(Withheld::AtOrAboveCompactAt);
        let withheld = |compact, nudge| effective(compact, nudge).nudge_withheld(true);
        assert_eq!(withheld((None, Some(400_000)), (None, Some(300_000))), None);
        assert_eq!(withheld((None, Some(400_000)), (None, Some(400_000))), late);
        assert_eq!(withheld((Some(85), None), (None, Some(300_000))), None, "unlike units");
        assert_eq!(withheld((None, Some(400_000)), (Some(60), None)), None, "unlike units");
        assert_eq!(
            withheld((Some(85), Some(400_000)), (Some(90), Some(300_000))),
            None,
            "the token nudge still comes first"
        );
        assert_eq!(withheld((Some(85), Some(400_000)), (Some(90), Some(500_000))), late);
        assert_eq!(
            effective((None, None), (None, Some(1))).nudge_withheld(false),
            Some(Withheld::HarnessCannotCompact)
        );
    }
}
