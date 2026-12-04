//! Harness manifests compiled into Muster: harnesses it reads off their screens and has no
//! adapter for. A harness with an adapter, and every harness Muster ships as a directory under
//! `extras/harnesses/`, is read by the manifest loader instead, as a person's is (Fencil
//! harness-catalog).

#[derive(Debug)]
pub struct Harness {
    pub id: &'static str,
    pub manifest_file: &'static str,
    pub manifest: &'static str,
}

macro_rules! bundled {
    ($id:literal, $file:literal) => {
        Harness {
            id: $id,
            manifest_file: $file,
            manifest: include_str!(concat!("../../muster-detect/manifests/", $file)),
        }
    };
}

pub static BUNDLED: &[Harness] = &[
    bundled!("amp", "amp.toml"),
    bundled!("cline", "cline.toml"),
    bundled!("cursor", "cursor.toml"),
    bundled!("devin", "devin.toml"),
    bundled!("droid", "droid.toml"),
    bundled!("gemini", "gemini.toml"),
    bundled!("copilot", "github-copilot.toml"),
    bundled!("grok", "grok.toml"),
    bundled!("hermes", "hermes.toml"),
    bundled!("kilo", "kilo.toml"),
    bundled!("kimi", "kimi.toml"),
    bundled!("kiro", "kiro.toml"),
    bundled!("maki", "maki.toml"),
    bundled!("pi", "pi.toml"),
    bundled!("qodercli", "qodercli.toml"),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    /// Every compiled manifest is in the catalog once, and no harness is both compiled in and
    /// shipped as a directory, where the directory would shadow it unseen.
    #[test]
    fn the_catalog_covers_every_compiled_manifest_and_no_shipped_directory() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let entries = |dir: &Path| -> BTreeSet<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        };
        let files: BTreeSet<_> =
            BUNDLED.iter().map(|harness| harness.manifest_file.to_string()).collect();
        assert_eq!(files.len(), BUNDLED.len(), "duplicate manifest file");
        assert_eq!(files, entries(&repo.join("crates/muster-detect/manifests")));
        let ids: BTreeSet<_> = BUNDLED.iter().map(|harness| harness.id).collect();
        assert_eq!(ids.len(), BUNDLED.len(), "duplicate harness ID");
        for directory in entries(&repo.join("extras/harnesses")) {
            assert!(
                !ids.contains(directory.as_str()),
                "{directory} is both compiled in and a shipped harness directory"
            );
        }
    }
}
