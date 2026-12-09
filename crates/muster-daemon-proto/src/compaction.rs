//! The compaction thresholds that apply to a pane, between the core's words for them and the
//! protocol's: the daemon publishes them on each pane's record, and a client reads them back.

use muster_core::compaction::{Effective, Resolved, Source, Withheld};

use crate as proto;

pub fn applied(effective: &Effective, withheld: Option<Withheld>) -> proto::AppliedCompaction {
    proto::AppliedCompaction {
        compact_at: Some(applied_threshold(&effective.compact_at)),
        nudge_at: Some(applied_threshold(&effective.nudge_at)),
        compact_at_tokens: Some(applied_tokens(&effective.compact_at_tokens)),
        nudge_at_tokens: Some(applied_tokens(&effective.nudge_at_tokens)),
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
        compact_at_tokens: read_applied_tokens(applied.compact_at_tokens.as_ref()),
        nudge_at_tokens: read_applied_tokens(applied.nudge_at_tokens.as_ref()),
    };
    Some((effective, withheld))
}

fn applied_threshold(resolved: &Resolved) -> proto::AppliedThreshold {
    proto::AppliedThreshold {
        percent: resolved.value.map(u32::from),
        ..applied_source(&resolved.source)
    }
}

fn applied_tokens(resolved: &Resolved<u64>) -> proto::AppliedThreshold {
    proto::AppliedThreshold { tokens: resolved.value, ..applied_source(&resolved.source) }
}

fn applied_source(source: &Source) -> proto::AppliedThreshold {
    let (source, from) = match source {
        Source::Unset => (proto::ThresholdSource::Unset, None),
        Source::Root => (proto::ThresholdSource::Root, None),
        Source::Harness(name) => (proto::ThresholdSource::Harness, Some(name.clone())),
        Source::Directory(path) => (proto::ThresholdSource::Directory, Some(path.clone())),
        Source::Pane => (proto::ThresholdSource::Pane, None),
    };
    proto::AppliedThreshold { source: i32::from(source), from, ..Default::default() }
}

fn read_applied_threshold(applied: Option<&proto::AppliedThreshold>) -> Resolved {
    let Some(applied) = applied else { return Resolved::unset() };
    Resolved {
        value: applied.percent.and_then(|percent| u8::try_from(percent).ok()),
        source: read_source(applied),
    }
}

fn read_applied_tokens(applied: Option<&proto::AppliedThreshold>) -> Resolved<u64> {
    let Some(applied) = applied else { return Resolved::unset() };
    Resolved { value: applied.tokens, source: read_source(applied) }
}

fn read_source(applied: &proto::AppliedThreshold) -> Source {
    let from = || applied.from.clone().unwrap_or_default();
    match applied.source() {
        proto::ThresholdSource::Unset => Source::Unset,
        proto::ThresholdSource::Root => Source::Root,
        proto::ThresholdSource::Harness => Source::Harness(from()),
        proto::ThresholdSource::Directory => Source::Directory(from()),
        proto::ThresholdSource::Pane => Source::Pane,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_applies_reads_back_with_its_sources() {
        let effective = Effective {
            compact_at: Resolved { value: None, source: Source::Harness("codex".to_string()) },
            nudge_at: Resolved {
                value: Some(50),
                source: Source::Directory("~/src/muster".to_string()),
            },
            compact_at_tokens: Resolved { value: Some(400_000), source: Source::Pane },
            nudge_at_tokens: Resolved::unset(),
        };
        let withheld = Some(Withheld::HarnessCannotCompact);
        assert_eq!(read_applied(Some(&applied(&effective, withheld))), Some((effective, withheld)));
        assert_eq!(read_applied(None), None);
    }
}
