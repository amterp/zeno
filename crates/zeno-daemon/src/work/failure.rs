//! Why work on a file or a program did not happen, as a word for code and words for a person.

use zeno_daemon_proto::WorkFailure;
use zeno_lua::host::IoFailure;

pub(super) fn said(reason: &'static str, error: String) -> IoFailure {
    IoFailure { reason, error: Some(error) }
}

pub(super) fn cancelled() -> IoFailure {
    worded(IoFailure::new("cancelled"))
}

/// It was never begun.
pub(super) fn unreachable(error: String) -> IoFailure {
    said("unreachable", error)
}

/// With words for a person, where `failure` has only a reason.
pub(super) fn worded(failure: IoFailure) -> IoFailure {
    let IoFailure { reason, error } = failure;
    let error = error.filter(|error| !error.is_empty()).unwrap_or_else(|| {
        let words = match reason {
            "cancelled" => "It was cancelled.",
            "far_limit" => "That machine is doing too much for this one already.",
            "home_unavailable" => "The home directory is not known.",
            "invalid_match" => "The pattern is not a regular expression.",
            "invalid_path" => "The path is not one a file can have.",
            "match_too_large" => "The pattern is too long.",
            "not_found" => "No such file or directory.",
            "not_regular" => "It is not a regular file.",
            "permission_denied" => "Permission denied.",
            "too_large" => "The file is too large.",
            _ => "It failed.",
        };
        words.to_string()
    });
    said(reason, error)
}

pub(super) fn to_wire(failure: IoFailure) -> WorkFailure {
    WorkFailure { reason: failure.reason.to_string(), error: failure.error.unwrap_or_default() }
}

/// A reason this daemon does not know, from a newer one, is an `io_error` that names it.
pub(super) fn from_wire(failure: WorkFailure) -> IoFailure {
    const KNOWN: [&str; 11] = [
        "cancelled",
        "far_limit",
        "home_unavailable",
        "invalid_match",
        "invalid_path",
        "io_error",
        "match_too_large",
        "not_found",
        "not_regular",
        "permission_denied",
        "too_large",
    ];
    let WorkFailure { reason, error } = failure;
    match KNOWN.into_iter().find(|known| *known == reason) {
        Some(reason) => worded(IoFailure { reason, error: Some(error) }),
        None if error.is_empty() => said("io_error", format!("It failed: {reason}.")),
        None => said("io_error", error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_crosses_with_its_reason_and_always_has_words() {
        let crossed = |failure| from_wire(to_wire(failure));
        let denied = said("permission_denied", "Permission denied (os error 13)".to_string());
        assert_eq!(crossed(denied.clone()), denied);
        assert_eq!(crossed(IoFailure::new("too_large")), worded(IoFailure::new("too_large")));
        let newer = WorkFailure { reason: "quota".into(), error: String::new() };
        assert_eq!(from_wire(newer), said("io_error", "It failed: quota.".to_string()));
    }
}
