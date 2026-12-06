//! `muster harness list` and `muster harness check`: what a daemon made of the detection
//! manifests it was given, and what it would make of one more.
//!
//! `list` asks the daemon, since only it knows which manifests the app sent and which files it
//! read. `check` asks nobody: it reads the file with the loader's own function, so what it says of
//! a file is what the daemon would say.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use muster_core::diagnostics::clock;
use muster_daemon_proto::{self as daemon_proto, ConnectionKind, ManifestSource};
use muster_detect::DirectoryAdapter;
use serde_json::{Value, json};

use crate::render::{NAME, QUIET};
use crate::{Trouble, daemon, environment, windowless};

/// Asks the daemon a pane runs on, or this install's, which manifests it has, and prints them.
pub fn list(
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let socket = daemon::socket_or_refusal(environment)?;
    let (stream, welcome) = daemon::connect_welcomed(&socket, ConnectionKind::Control)?;
    if let Some(refused) = daemon_proto::version::too_old(
        daemon::OURS,
        welcome.protocol.as_ref(),
        daemon_proto::version::HARNESS_LIST,
        "say which harnesses it detects",
        "read",
    ) {
        return Err(Trouble::Refused(refused));
    }
    let service = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(daemon_proto::session_request::Request::ReadHarnesses(
            daemon_proto::session_request::ReadHarnesses {},
        )),
    });
    let answer = windowless::answered(stream, &socket, service)?;
    let Some(daemon_proto::answer::Detail::Harnesses(harnesses)) = answer.detail else {
        return Err(Trouble::Refused(format!(
            "the muster-daemon at {} answered with no list of harnesses ({}). That is a bug in \
             the daemon.",
            socket.display(),
            answer.reason
        )));
    };
    if !harnesses.loaded {
        return Err(Trouble::Unanswered(format!(
            "the muster-daemon at {} has not finished loading its detection manifests, which it \
             does just after it starts. Ask again in a moment.",
            socket.display()
        )));
    }
    let refreshed = refreshed(environment, &harnesses);
    let _ = if json {
        writeln!(out, "{}", list_json(&harnesses, &refreshed))
    } else {
        writeln!(out, "{}", list_text(&harnesses, &refreshed))
    };
    Ok(())
}

/// When a refresh on this machine last changed each listed harness's copy of its adapter.
fn refreshed(
    environment: &BTreeMap<String, String>,
    harnesses: &daemon_proto::Harnesses,
) -> BTreeMap<String, i64> {
    let Some(home) = environment::muster_home(environment) else { return BTreeMap::new() };
    harnesses
        .manifests
        .iter()
        .filter_map(|manifest| {
            let checked = super::copies::read(Path::new(&home), &manifest.id)?;
            Some((manifest.id.clone(), checked.refreshed_at_ms?))
        })
        .collect()
}

fn list_text(harnesses: &daemon_proto::Harnesses, refreshed: &BTreeMap<String, i64>) -> String {
    let mut lines = vec![format!("Detection engine {}.", harnesses.engine)];
    for (directory, what) in [
        (&harnesses.shipped, "Muster's own harness directories are read from"),
        (&harnesses.synced, "Harness directories synced from another machine are read from"),
        (&harnesses.harness_directories, "Your harness directories are read from"),
        (&harnesses.overrides, "Overrides are read from"),
    ] {
        if !directory.is_empty() {
            lines.push(format!("{what} {directory}."));
        }
    }
    for directory in &harnesses.packages {
        lines.push(format!("A package's harness directories are read from {directory}."));
    }
    lines.push(String::new());
    let width = harnesses.manifests.iter().map(|manifest| manifest.id.len()).max().unwrap_or(0);
    for manifest in &harnesses.manifests {
        let mut said = vec![source_text(manifest.source(), &manifest.origin, &manifest.package)];
        if !manifest.adapter.is_empty() {
            let elsewhere = !manifest.adapter_directory.is_empty()
                && manifest.adapter_directory != manifest.origin;
            said.push(if elsewhere {
                format!("adapter {} from {}", manifest.adapter, manifest.adapter_directory)
            } else {
                format!("adapter {}", manifest.adapter)
            });
        }
        if let Some(engine) = manifest.min_engine_version {
            said.push(format!("needs engine {engine}"));
        }
        if !manifest.version.is_empty() {
            said.push(format!("version {}", manifest.version));
        }
        if !manifest.aliases.is_empty() {
            said.push(format!("also {}", manifest.aliases.join(", ")));
        }
        lines.push(format!(
            "{}{:width$}{}  {}",
            NAME.render(),
            manifest.id,
            NAME.render_reset(),
            said.join(" · ")
        ));
        for shadowed in &manifest.shadowed {
            lines.push(format!(
                "{:width$}  {}shadows {}{}",
                "",
                QUIET.render(),
                source_text(shadowed.source(), &shadowed.origin, &shadowed.package),
                QUIET.render_reset()
            ));
        }
        if let Some(&at_ms) = refreshed.get(&manifest.id) {
            lines.push(format!(
                "{:width$}  {}adapter refreshed {}; sessions started before then still run the \
                 adapter they loaded at start, until they restart{}",
                "",
                QUIET.render(),
                clock::format_iso8601(at_ms),
                QUIET.render_reset()
            ));
        }
    }
    for (heading, problems) in
        [("Ignored", &harnesses.ignored), ("Loaded, with warnings", &harnesses.warnings)]
    {
        if problems.is_empty() {
            continue;
        }
        lines.push(String::new());
        lines.push(format!("{}{heading}{}", NAME.render(), NAME.render_reset()));
        for problem in problems {
            lines.push(format!(
                "  {}",
                source_text(problem.source(), &problem.origin, &problem.package)
            ));
            for line in problem.problem.lines() {
                lines.push(format!("    {}{line}{}", QUIET.render(), QUIET.render_reset()));
            }
        }
    }
    lines.join("\n")
}

fn source_text(source: ManifestSource, origin: &str, package: &str) -> String {
    match source {
        ManifestSource::BuiltIn => "built in".to_string(),
        ManifestSource::App => format!("sent by the app as {origin}"),
        ManifestSource::Override | ManifestSource::Directory => origin.to_string(),
        ManifestSource::Shipped => format!("shipped at {origin}"),
        ManifestSource::Synced => format!("synced at {origin}"),
        ManifestSource::Package => format!("package {package} at {origin}"),
        ManifestSource::Unspecified => {
            format!("from somewhere this muster does not know ({origin}), so the daemon is newer")
        }
    }
}

fn list_json(harnesses: &daemon_proto::Harnesses, refreshed: &BTreeMap<String, i64>) -> Value {
    let problems = |problems: &[daemon_proto::IgnoredManifest]| {
        problems
            .iter()
            .map(|problem| {
                let mut listed = json!({ "problem": problem.problem });
                source_json(&mut listed, problem.source(), &problem.origin, &problem.package);
                listed
            })
            .collect::<Vec<_>>()
    };
    let given = |text: &String| (!text.is_empty()).then_some(text.clone());
    json!({
        "engine": harnesses.engine,
        "overrides": harnesses.overrides,
        "harness_directories": given(&harnesses.harness_directories),
        "shipped": given(&harnesses.shipped),
        "synced": given(&harnesses.synced),
        "packages": harnesses.packages,
        "manifests": harnesses.manifests.iter().map(|manifest| {
            let mut listed = json!({
                "id": manifest.id,
                "version": given(&manifest.version),
                "min_engine_version": manifest.min_engine_version,
                "aliases": manifest.aliases,
                "adapter": given(&manifest.adapter),
                "adapter_directory": given(&manifest.adapter_directory),
                "adapter_refreshed_at": refreshed.get(&manifest.id).map(|&at_ms| {
                    clock::format_iso8601(at_ms)
                }),
                "shadowed": manifest.shadowed.iter().map(|shadowed| {
                    let mut listed = json!({});
                    source_json(&mut listed, shadowed.source(), &shadowed.origin, &shadowed.package);
                    listed
                }).collect::<Vec<_>>(),
            });
            source_json(&mut listed, manifest.source(), &manifest.origin, &manifest.package);
            listed
        }).collect::<Vec<_>>(),
        "ignored": problems(&harnesses.ignored),
        "warnings": problems(&harnesses.warnings),
    })
}

/// Adds `source`, and where it came from under a key saying what kind of place that is.
fn source_json(object: &mut Value, source: ManifestSource, origin: &str, package: &str) {
    let (name, origin_key) = match source {
        ManifestSource::BuiltIn => ("built-in", None),
        ManifestSource::App => ("app", Some("app_manifest")),
        ManifestSource::Override => ("override", Some("path")),
        ManifestSource::Shipped => ("shipped", Some("path")),
        ManifestSource::Directory => ("directory", Some("path")),
        ManifestSource::Synced => ("synced", Some("path")),
        ManifestSource::Package => ("package", Some("path")),
        ManifestSource::Unspecified => ("unknown", Some("origin")),
    };
    object["source"] = name.into();
    if let Some(key) = origin_key {
        object[key] = origin.into();
    }
    if source == ManifestSource::Package {
        object["package"] = package.into();
    }
}

/// Reads `path` as the daemon would read it: a directory as a harness directory, anything else
/// as a file in its override directory. Says whether the daemon would use it, and refuses, with
/// the daemon's own reason, when it would not.
pub fn check(
    path: &Path,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    if path.is_dir() {
        return check_directory(path, environment, json, out);
    }
    let shown = path.display();
    let checked = if muster_detect::is_override_file(path) {
        muster_detect::read_override(path).and_then(|(manifest, text)| {
            resolves(&manifest, environment).map(|()| (manifest, text))
        })
    } else {
        Err("the daemon reads only files ending in .toml from its override directory, so it \
             would never read this one"
            .to_string())
    };
    let engine = muster_detect::ENGINE_VERSION;
    let (manifest, text) = match checked {
        Ok(read) => read,
        Err(problem) => {
            if json {
                let _ = writeln!(
                    out,
                    "{}",
                    json!({ "path": shown.to_string(), "valid": false, "problem": problem })
                );
            }
            return Err(Trouble::Refused(format!(
                "checked against detection engine {engine}, this muster's, the daemon would \
                 ignore {shown}:\n{}",
                problem.trim_end()
            )));
        }
    };
    let id = manifest.id();
    let replaces = musters_own(environment, id);
    let min_engine = muster_detect::Manifest::required_engine(&text);
    let version = manifest.version();
    let extends = manifest.extends();
    let _ = if json {
        writeln!(
            out,
            "{}",
            json!({
                "path": shown.to_string(),
                "valid": true,
                "id": id,
                "version": version,
                "min_engine_version": min_engine,
                "engine": engine,
                "extends": extends,
                "replaces_musters_own": replaces,
            })
        )
    } else {
        let mut about = vec![format!("the manifest for {id}")];
        if let Some(version) = &version {
            about.push(format!("version {version}"));
        }
        if let Some(base) = extends {
            about.push(format!("extends {base}"));
        }
        if let Some(min_engine) = min_engine {
            about.push(format!("needs engine {min_engine}"));
        }
        let directory = environment::muster_home(environment).map_or_else(
            || "the override directory".to_string(),
            |home| format!("{}/agent-detection/", home.trim_end_matches('/')),
        );
        let effect = if replaces {
            format!("would replace Muster's own manifest for {id}")
        } else {
            format!("would add {id}, which Muster has no harness for")
        };
        writeln!(
            out,
            "{shown}: {}. Valid for detection engine {engine}, this muster's.\nIn {directory} it \
             {effect}.",
            about.join(", ")
        )
    };
    Ok(())
}

/// Whether `id` is a harness Muster has of its own: compiled in, or in the harness directories
/// it ships beside this CLI.
fn musters_own(environment: &BTreeMap<String, String>, id: &str) -> bool {
    let shipped = super::extras(environment, std::env::current_exe().ok())
        .ok()
        .map(|extras| extras.join("harnesses"));
    let (own, _) = muster_detect::Manifests::load(&muster_detect::Sources {
        shipped: shipped.as_deref(),
        ..muster_detect::Sources::default()
    });
    own.agents().any(|agent| agent.id() == id)
}

/// Nothing for a manifest that extends none, else for one that extends another the loader's
/// reason it cannot be laid over its base on this machine, if any.
fn resolves(
    manifest: &muster_detect::Written,
    environment: &BTreeMap<String, String>,
) -> Result<(), String> {
    if manifest.extends().is_none() {
        return Ok(());
    }
    super::loaded(environment).resolve_written(manifest).map(|_| ())
}

/// [`check`] for a harness directory, read with the loader's own function.
#[expect(clippy::too_many_lines, reason = "formats the check result in text and JSON")]
fn check_directory(
    path: &Path,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let shown = path.display();
    let engine = muster_detect::ENGINE_VERSION;
    let contract = muster_adapters::directory::CONTRACT;
    let read = muster_detect::read_harness_directory(path).and_then(|harness| {
        let manifests = super::loaded_with_directory(environment, path, harness.clone());
        manifests.resolve_written(&harness.manifest).map(|_| (harness, manifests))
    });
    let (harness, manifests) = match read {
        Ok(read) => read,
        Err(problem) => {
            if json {
                let _ = writeln!(
                    out,
                    "{}",
                    json!({ "path": shown.to_string(), "valid": false, "problem": problem })
                );
            }
            return Err(Trouble::Refused(format!(
                "checked against detection engine {engine} and adapter contract {contract}, this \
                 muster's, the daemon would ignore the harness directory {shown}: {}",
                problem.trim_end()
            )));
        }
    };
    let id = harness.manifest.id();
    let replaces = musters_own(environment, id);
    let version = harness.manifest.version();
    let extends = harness.manifest.extends();
    let min_engine = muster_detect::Manifest::required_engine(&harness.text);
    // The daemon keeps the highest layer's adapter for an id, and a variant with none runs its
    // base's, so the one in use may be in another directory than this.
    let adapter = manifests.adapter_for(id);
    let adapter_directory =
        adapter.map(|adapter| adapter.directory.as_path()).filter(|directory| *directory != path);
    let _ = if json {
        writeln!(
            out,
            "{}",
            json!({
                "path": shown.to_string(),
                "valid": true,
                "id": id,
                "version": version,
                "min_engine_version": min_engine,
                "engine": engine,
                "extends": extends,
                "adapter": adapter.map(DirectoryAdapter::name),
                "adapter_directory": adapter.map(|adapter| adapter.directory.display().to_string()),
                "contract": contract,
                "unknown_keys": harness.unknown_keys,
                "adapter_problem": harness.adapter_problem,
                "replaces_musters_own": replaces,
            })
        )
    } else {
        let mut about = vec![format!("the harness {id}")];
        if let Some(version) = &version {
            about.push(format!("version {version}"));
        }
        if let Some(base) = extends {
            about.push(format!("extends {base}"));
        }
        if let Some(min_engine) = min_engine {
            about.push(format!("needs engine {min_engine}"));
        }
        about.push(match (adapter, adapter_directory) {
            (Some(adapter), Some(directory)) => {
                format!("adapter {}, from {}", adapter.name(), directory.display())
            }
            (Some(adapter), None) => format!("adapter {}", adapter.name()),
            (None, _) => "no adapter".to_string(),
        });
        let directory = environment::muster_home(environment).map_or_else(
            || "your harness directories".to_string(),
            |home| format!("{}/harnesses/", home.trim_end_matches('/')),
        );
        let effect = if replaces {
            format!("would be used over Muster's own {id}")
        } else {
            format!("would add {id}, which Muster has no harness for")
        };
        let adapter_warning = match &harness.adapter_problem {
            Some(problem) => format!(
                "\nWarning: its adapter.toml could not be loaded (detection is kept without the \
                 adapter): {problem}"
            ),
            None => String::new(),
        };
        let unknown = if harness.unknown_keys.is_empty() {
            String::new()
        } else {
            format!(
                "\nIts adapter.toml has keys this muster does not read, which it would ignore: {}.",
                harness.unknown_keys.join(", ")
            )
        };
        let valid_for = if harness.adapter_problem.is_some() {
            format!("Valid for detection engine {engine}, this muster's.")
        } else {
            format!(
                "Valid for detection engine {engine} and adapter contract {contract}, this muster's."
            )
        };
        writeln!(
            out,
            "{shown}: {}. {valid_for}\nIn {directory} it {effect}.{adapter_warning}{unknown}",
            about.join(", ")
        )
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harnesses() -> daemon_proto::Harnesses {
        daemon_proto::Harnesses {
            loaded: true,
            engine: 21,
            overrides: "/h/agent-detection".to_string(),
            manifests: vec![
                daemon_proto::LoadedManifest {
                    id: "claude".to_string(),
                    source: ManifestSource::App.into(),
                    origin: "claude.toml".to_string(),
                    version: "2026.1".to_string(),
                    min_engine_version: Some(20),
                    aliases: vec!["claude-code".to_string()],
                    ..Default::default()
                },
                daemon_proto::LoadedManifest {
                    id: "sprocket".to_string(),
                    source: ManifestSource::Override.into(),
                    origin: "/h/agent-detection/sprocket.toml".to_string(),
                    ..Default::default()
                },
                daemon_proto::LoadedManifest {
                    id: "widget".to_string(),
                    source: ManifestSource::Directory.into(),
                    origin: "/h/harnesses/widget".to_string(),
                    adapter: "Widget".to_string(),
                    adapter_directory: "/h/harnesses/widget".to_string(),
                    shadowed: vec![daemon_proto::ManifestOrigin {
                        source: ManifestSource::Shipped.into(),
                        origin: "/m/extras/harnesses/widget".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ignored: vec![daemon_proto::IgnoredManifest {
                source: ManifestSource::Override.into(),
                origin: "/h/agent-detection/broken.toml".to_string(),
                problem: "TOML parse error at line 1\nexpected a value".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// A package's harness says which package and commit it came from, in text and in JSON.
    #[test]
    fn a_package_s_harness_names_its_package() {
        let mut harnesses = harnesses();
        harnesses.packages = vec!["/h/packages/widgets/harnesses".to_string()];
        harnesses.manifests.push(daemon_proto::LoadedManifest {
            id: "gadget".to_string(),
            source: ManifestSource::Package.into(),
            origin: "/h/packages/widgets/harnesses/gadget".to_string(),
            package: "widgets@0123456789ab".to_string(),
            ..Default::default()
        });
        let text = list_text(&harnesses, &BTreeMap::new());
        let text = anstream::adapter::strip_str(&text).to_string();
        assert!(
            text.contains(
                "A package's harness directories are read from /h/packages/widgets/harnesses."
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "gadget    package widgets@0123456789ab at /h/packages/widgets/harnesses/gadget"
            ),
            "{text}"
        );
        let json = list_json(&harnesses, &BTreeMap::new());
        assert_eq!(json["manifests"][3]["source"], "package");
        assert_eq!(json["manifests"][3]["package"], "widgets@0123456789ab");
        assert_eq!(json["packages"][0], "/h/packages/widgets/harnesses");
    }

    #[test]
    fn the_list_says_each_source_and_every_line_of_why_a_file_was_ignored() {
        let text = list_text(&harnesses(), &BTreeMap::new());
        let text = anstream::adapter::strip_str(&text).to_string();
        assert!(text.starts_with("Detection engine 21.\nOverrides are read from /h/"), "{text}");
        assert!(
            text.contains(
                "claude    sent by the app as claude.toml · needs engine 20 · version 2026.1 · \
                 also claude-code"
            ),
            "{text}"
        );
        assert!(text.contains("sprocket  /h/agent-detection/sprocket.toml\n"), "{text}");
        assert!(
            text.contains(
                "widget    /h/harnesses/widget · adapter Widget\n          shadows shipped at \
                 /m/extras/harnesses/widget\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "Ignored\n  /h/agent-detection/broken.toml\n    TOML parse error at line 1\n    \
                 expected a value"
            ),
            "{text}"
        );
    }

    /// A session keeps the adapter it loaded at start, so the list says when a refresh changed
    /// the copy a harness loads from.
    #[test]
    fn a_refreshed_adapter_is_listed_with_when_it_was_refreshed() {
        let refreshed = BTreeMap::from([("widget".to_string(), 1_796_400_000_123)]);
        let text = list_text(&harnesses(), &refreshed);
        let text = anstream::adapter::strip_str(&text).to_string();
        assert!(
            text.contains(
                "/m/extras/harnesses/widget
          adapter refreshed \
                 2026-12-04T16:00:00.123Z; sessions started before then still run the adapter \
                 they loaded at start, until they restart
"
            ),
            "{text}"
        );
        let json = list_json(&harnesses(), &refreshed);
        assert_eq!(json["manifests"][2]["adapter_refreshed_at"], "2026-12-04T16:00:00.123Z");
        assert!(json["manifests"][0]["adapter_refreshed_at"].is_null());
    }

    #[test]
    fn the_listed_json_names_where_each_manifest_came_from_by_kind() {
        let json = list_json(&harnesses(), &BTreeMap::new());
        assert_eq!(json["manifests"][0]["source"], "app");
        assert_eq!(json["manifests"][0]["app_manifest"], "claude.toml");
        assert_eq!(json["manifests"][1]["source"], "override");
        assert_eq!(json["manifests"][1]["path"], "/h/agent-detection/sprocket.toml");
        assert!(json["manifests"][1]["version"].is_null(), "{json}");
        assert_eq!(json["manifests"][2]["source"], "directory");
        assert_eq!(json["manifests"][2]["adapter"], "Widget");
        assert_eq!(json["manifests"][2]["shadowed"][0]["source"], "shipped");
        assert_eq!(json["manifests"][2]["shadowed"][0]["path"], "/m/extras/harnesses/widget");
        assert_eq!(json["ignored"][0]["path"], "/h/agent-detection/broken.toml");
        assert_eq!(json["ignored"][0]["problem"], "TOML parse error at line 1\nexpected a value");
    }

    /// A synced directory is named as one wherever it shows: in use, shadowed by the machine's
    /// own, and refused.
    #[test]
    fn a_synced_directory_says_it_was_synced_in_use_shadowed_and_refused() {
        let synced = |name: &str| format!("/h/synced/harnesses/{name}");
        let listed = daemon_proto::Harnesses {
            loaded: true,
            engine: 21,
            synced: "/h/synced/harnesses".to_string(),
            harness_directories: "/h/harnesses".to_string(),
            manifests: vec![
                daemon_proto::LoadedManifest {
                    id: "gadget".to_string(),
                    source: ManifestSource::Synced.into(),
                    origin: synced("gadget"),
                    adapter: "Gadget".to_string(),
                    adapter_directory: synced("gadget"),
                    ..Default::default()
                },
                daemon_proto::LoadedManifest {
                    id: "widget".to_string(),
                    source: ManifestSource::Directory.into(),
                    origin: "/h/harnesses/widget".to_string(),
                    shadowed: vec![daemon_proto::ManifestOrigin {
                        source: ManifestSource::Synced.into(),
                        origin: synced("widget"),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ignored: vec![daemon_proto::IgnoredManifest {
                source: ManifestSource::Synced.into(),
                origin: synced("broken"),
                problem: "it has no manifest.toml".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let text = anstream::adapter::strip_str(&list_text(&listed, &BTreeMap::new())).to_string();
        assert!(
            text.contains(
                "Harness directories synced from another machine are read from \
                 /h/synced/harnesses.\nYour harness directories are read from /h/harnesses."
            ),
            "{text}"
        );
        assert!(
            text.contains("gadget  synced at /h/synced/harnesses/gadget · adapter Gadget\n"),
            "{text}"
        );
        assert!(text.contains("        shadows synced at /h/synced/harnesses/widget"), "{text}");
        assert!(
            text.ends_with(
                "Ignored\n  synced at /h/synced/harnesses/broken\n    it has no manifest.toml"
            ),
            "{text}"
        );

        let json = list_json(&listed, &BTreeMap::new());
        assert_eq!(json["synced"], "/h/synced/harnesses");
        assert_eq!(json["manifests"][0]["source"], "synced");
        assert_eq!(json["manifests"][0]["path"], synced("gadget"));
        assert_eq!(json["manifests"][1]["shadowed"][0]["source"], "synced");
        assert_eq!(json["ignored"][0]["source"], "synced");
        assert_eq!(json["ignored"][0]["path"], synced("broken"));
    }
}
