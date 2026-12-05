//! The compaction thresholds that apply to a pane, between the core's words for them and the
//! protocol's: the daemon publishes them on each pane's record, and a client reads them back.

use muster_core::compaction::{Effective, Resolved, Source, Withheld};

use crate as proto;

pub fn applied(effective: &Effective, withheld: Option<Withheld>) -> proto::AppliedCompaction {
    proto::AppliedCompaction {
        compact_at: Some(applied_threshold(&effective.compact_at)),
        nudge_at: Some(applied_threshold(&effective.nudge_at)),
        nudge_withheld: i32::from(match withheld {
            None => proto::NudgeWithheld::None,
            Some(Withheld::AtOrAboveCompactAt) => proto::NudgeWithheld::AtOrAboveCompactAt,
            Some(Withheld::HarnessCannotCompact) => proto::NudgeWithheld::HarnessCannotCompact,
        }),
    }
}

/// What a daemon said applies to a pane, with why its nudge is withheld. None from a daemon
/// that says nothing of it.
pub fn read_applied(
    applied: Option<&proto::AppliedCompaction>,
) -> Option<(Effective, Option<Withheld>)> {
    let applied = applied?;
    let withheld = match applied.nudge_withheld() {
        proto::NudgeWithheld::None => None,
        proto::NudgeWithheld::AtOrAboveCompactAt => Some(Withheld::AtOrAboveCompactAt),
        proto::NudgeWithheld::HarnessCannotCompact => Some(Withheld::HarnessCannotCompact),
    };
    let effective = Effective {
        compact_at: read_applied_threshold(applied.compact_at.as_ref()),
        nudge_at: read_applied_threshold(applied.nudge_at.as_ref()),
    };
    Some((effective, withheld))
}

fn applied_threshold(resolved: &Resolved) -> proto::AppliedThreshold {
    let (source, from) = match &resolved.source {
        Source::Unset => (proto::ThresholdSource::Unset, None),
        Source::Root => (proto::ThresholdSource::Root, None),
        Source::Harness(name) => (proto::ThresholdSource::Harness, Some(name.clone())),
        Source::Directory(path) => (proto::ThresholdSource::Directory, Some(path.clone())),
        Source::Pane => (proto::ThresholdSource::Pane, None),
    };
    proto::AppliedThreshold {
        percent: resolved.percent.map(u32::from),
        source: i32::from(source),
        from,
    }
}

fn read_applied_threshold(applied: Option<&proto::AppliedThreshold>) -> Resolved {
    let Some(applied) = applied else {
        return Resolved { percent: None, source: Source::Unset };
    };
    let from = || applied.from.clone().unwrap_or_default();
    Resolved {
        percent: applied.percent.and_then(|percent| u8::try_from(percent).ok()),
        source: match applied.source() {
            proto::ThresholdSource::Unset => Source::Unset,
            proto::ThresholdSource::Root => Source::Root,
            proto::ThresholdSource::Harness => Source::Harness(from()),
            proto::ThresholdSource::Directory => Source::Directory(from()),
            proto::ThresholdSource::Pane => Source::Pane,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_applies_reads_back_with_its_sources() {
        let effective = Effective {
            compact_at: Resolved { percent: None, source: Source::Harness("codex".to_string()) },
            nudge_at: Resolved {
                percent: Some(50),
                source: Source::Directory("~/src/muster".to_string()),
            },
        };
        let withheld = Some(Withheld::HarnessCannotCompact);
        assert_eq!(read_applied(Some(&applied(&effective, withheld))), Some((effective, withheld)));
        assert_eq!(read_applied(None), None);
    }
}
