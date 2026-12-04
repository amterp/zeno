//! muster-detect's integration tests, as one binary rather than one per file: see docs/testing.md.

mod detection;
mod harnesses;
mod identification;
mod prompt;
mod screen_text;
mod sessions;

/// Every manifest this checkout ships, compiled in or in `extras/harnesses/`.
fn shipped() -> muster_detect::Manifests {
    let root = conformance::repo_root().join("extras/harnesses");
    let (manifests, warnings) = muster_detect::Manifests::shipped(&root);
    assert!(warnings.is_empty(), "{warnings:?}");
    manifests
}
