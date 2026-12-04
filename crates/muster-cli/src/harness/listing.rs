//! `muster harness list` and `muster harness check`: what a daemon made of the detection
//! manifests it was given, and what it would make of one more.
//!
//! `list` asks the daemon, since only it knows which manifests the app sent and which files it
//! read. `check` asks nobody: it reads the file with the loader's own function, so what it says of
//! a file is what the daemon would say.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use muster_daemon_proto::{self as daemon_proto, ConnectionKind, ManifestSource};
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
    let _ = if json {
        writeln!(out, "{}", list_json(&harnesses))
    } else {
        writeln!(out, "{}", list_text(&harnesses))
    };
    Ok(())
}

fn list_text(harnesses: &daemon_proto::Harnesses) -> String {
    let mut lines = vec![if harnesses.overrides.is_empty() {
        format!("Detection engine {}. This daemon reads no overrides.", harnesses.engine)
    } else {
        format!(
            "Detection engine {}. Overrides are read from {}.",
            harnesses.engine, harnesses.overrides
        )
    }];
    lines.push(String::new());
    let width = harnesses.manifests.iter().map(|manifest| manifest.id.len()).max().unwrap_or(0);
    for manifest in &harnesses.manifests {
        let mut said = vec![source_text(manifest.source(), &manifest.origin)];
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
    }
    if !harnesses.ignored.is_empty() {
        lines.push(String::new());
        lines.push(format!("{}Ignored{}", NAME.render(), NAME.render_reset()));
        for ignored in &harnesses.ignored {
            lines.push(format!("  {}", source_text(ignored.source(), &ignored.origin)));
            for line in ignored.problem.lines() {
                lines.push(format!("    {}{line}{}", QUIET.render(), QUIET.render_reset()));
            }
        }
    }
    lines.join("\n")
}

fn source_text(source: ManifestSource, origin: &str) -> String {
    match source {
        ManifestSource::BuiltIn => "built in".to_string(),
        ManifestSource::App => format!("sent by the app as {origin}"),
        ManifestSource::Override => origin.to_string(),
        ManifestSource::Unspecified => {
            format!("from somewhere this muster does not know ({origin}), so the daemon is newer")
        }
    }
}

fn list_json(harnesses: &daemon_proto::Harnesses) -> Value {
    json!({
        "engine": harnesses.engine,
        "overrides": harnesses.overrides,
        "manifests": harnesses.manifests.iter().map(|manifest| {
            let mut listed = json!({
                "id": manifest.id,
                "version": (!manifest.version.is_empty()).then_some(&manifest.version),
                "min_engine_version": manifest.min_engine_version,
                "aliases": manifest.aliases,
            });
            source_json(&mut listed, manifest.source(), &manifest.origin);
            listed
        }).collect::<Vec<_>>(),
        "ignored": harnesses.ignored.iter().map(|ignored| {
            let mut listed = json!({ "problem": ignored.problem });
            source_json(&mut listed, ignored.source(), &ignored.origin);
            listed
        }).collect::<Vec<_>>(),
    })
}

/// Adds `source`, and where it came from under a key saying what kind of place that is.
fn source_json(object: &mut Value, source: ManifestSource, origin: &str) {
    let (name, origin_key) = match source {
        ManifestSource::BuiltIn => ("built-in", None),
        ManifestSource::App => ("app", Some("app_manifest")),
        ManifestSource::Override => ("override", Some("path")),
        ManifestSource::Unspecified => ("unknown", Some("origin")),
    };
    object["source"] = name.into();
    if let Some(key) = origin_key {
        object[key] = origin.into();
    }
}

/// Reads `path` as the daemon would read it from its override directory, and says whether the
/// daemon would use it. Refused, with the daemon's own reason, when it would not.
pub fn check(
    path: &Path,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let shown = path.display();
    let checked = if muster_detect::is_override_file(path) {
        muster_detect::read_override(path)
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
    let replaces_built_in =
        muster_adapters::catalog::BUNDLED.iter().any(|harness| harness.id == id);
    let min_engine = muster_detect::Manifest::required_engine(&text);
    let version = manifest.version().map(ToString::to_string);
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
                "replaces_built_in": replaces_built_in,
            })
        )
    } else {
        let mut about = vec![format!("the manifest for {id}")];
        if let Some(version) = &version {
            about.push(format!("version {version}"));
        }
        if let Some(min_engine) = min_engine {
            about.push(format!("needs engine {min_engine}"));
        }
        let directory = environment::muster_home(environment).map_or_else(
            || "the override directory".to_string(),
            |home| format!("{}/agent-detection/", home.trim_end_matches('/')),
        );
        let effect = if replaces_built_in {
            format!("would replace the built-in {id}")
        } else {
            format!("would add {id}, which no built-in manifest detects")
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
                },
                daemon_proto::LoadedManifest {
                    id: "sprocket".to_string(),
                    source: ManifestSource::Override.into(),
                    origin: "/h/agent-detection/sprocket.toml".to_string(),
                    ..Default::default()
                },
            ],
            ignored: vec![daemon_proto::IgnoredManifest {
                source: ManifestSource::Override.into(),
                origin: "/h/agent-detection/broken.toml".to_string(),
                problem: "TOML parse error at line 1\nexpected a value".to_string(),
            }],
        }
    }

    #[test]
    fn the_list_says_each_source_and_every_line_of_why_a_file_was_ignored() {
        let text = list_text(&harnesses());
        let text = anstream::adapter::strip_str(&text).to_string();
        assert!(text.starts_with("Detection engine 21. Overrides are read from /h/"), "{text}");
        assert!(
            text.contains(
                "claude    sent by the app as claude.toml · needs engine 20 · version 2026.1 · \
                 also claude-code"
            ),
            "{text}"
        );
        assert!(text.contains("sprocket  /h/agent-detection/sprocket.toml\n"), "{text}");
        assert!(
            text.ends_with(
                "Ignored\n  /h/agent-detection/broken.toml\n    TOML parse error at line 1\n    \
                 expected a value"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_listed_json_names_where_each_manifest_came_from_by_kind() {
        let json = list_json(&harnesses());
        assert_eq!(json["manifests"][0]["source"], "app");
        assert_eq!(json["manifests"][0]["app_manifest"], "claude.toml");
        assert_eq!(json["manifests"][1]["source"], "override");
        assert_eq!(json["manifests"][1]["path"], "/h/agent-detection/sprocket.toml");
        assert!(json["manifests"][1]["version"].is_null(), "{json}");
        assert_eq!(json["ignored"][0]["path"], "/h/agent-detection/broken.toml");
        assert_eq!(json["ignored"][0]["problem"], "TOML parse error at line 1\nexpected a value");
    }
}
