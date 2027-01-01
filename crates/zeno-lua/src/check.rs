//! What `zeno plugin check` does (`docs/lua-plugins.md`, section 15.1): compile every file,
//! run `init.lua` against a host that refuses every intent, read the pane types, and say what the
//! plugin registered and defines.

use std::sync::Arc;

use mlua::chunk::ChunkMode;
use zeno_core::input::{Bindings, Chord, TEXT_EDITING};
use zeno_core::plugin_action::ActionRunOn;

use crate::declaration::Declaration;
use crate::host::{Clock, FakeClock};
use crate::loader::{PluginSource, is_lua};
use crate::pane_type;
use crate::plugin::Limits;
use crate::program_type::ProgramFile;
use crate::runtime::{LoadOutcome, PluginStatus, Registered, Runtime, describe};
use crate::sandbox;
use crate::source_check;
use crate::store::MemoryStore;
use crate::testing::RecordingHost;

#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub plugin: String,
    pub version: String,
    /// What the plugin registered, when `init.lua` ran to its end.
    pub status: Option<PluginStatus>,
    /// The pane types that can be read.
    pub types: Vec<CheckedType>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckedType {
    pub name: String,
    pub content: &'static str,
    pub file: String,
}

impl Checked {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn render(&self) -> String {
        let mut lines = vec![format!("{} {}", self.plugin, self.version).trim_end().to_string()];
        if let Some(status) = &self.status {
            let mut list = |what: &str, registered: &[Registered]| {
                lines.push(format!("  {what}: {}", registered.len()));
                lines.extend(
                    registered.iter().map(|one| format!("    {} at {}", one.handler, one.at)),
                );
            };
            list("listeners", &status.listeners);
            list("timers", &status.timers);
            list("actions", &status.actions);
            list("commands", &status.commands);
        }
        if !self.types.is_empty() {
            lines.push(format!("  pane types: {}", self.types.len()));
            lines.extend(
                self.types
                    .iter()
                    .map(|each| format!("    {} ({}) in {}", each.name, each.content, each.file)),
            );
        }
        lines.extend(self.errors.iter().map(|error| format!("error: {error}")));
        lines.extend(self.warnings.iter().map(|warning| format!("warning: {warning}")));
        lines.push(if self.ok() { "ok".to_string() } else { "failed".to_string() });
        lines.join("\n") + "\n"
    }
}

impl Checked {
    pub fn to_json(&self) -> crate::host::Json {
        let list = |registered: &[Registered]| {
            registered
                .iter()
                .map(|one| serde_json::json!({ "handler": one.handler, "at": one.at }))
                .collect::<Vec<_>>()
        };
        let status = self.status.as_ref();
        serde_json::json!({
            "plugin": self.plugin,
            "version": self.version,
            "ok": self.ok(),
            "errors": self.errors,
            "warnings": self.warnings,
            "listeners": status.map(|status| list(&status.listeners)),
            "timers": status.map(|status| list(&status.timers)),
            "actions": status.map(|status| list(&status.actions)),
            "commands": status.map(|status| list(&status.commands)),
            "pane_types": self.types.iter().map(|each| {
                serde_json::json!({ "name": each.name, "content": each.content, "file": each.file })
            }).collect::<Vec<_>>(),
        })
    }
}

pub fn check(source: &PluginSource) -> Checked {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    match sandbox::new_state(Limits::default().memory_bytes) {
        Ok(lua) => {
            for (file, text) in source.files.iter().filter(|(file, _)| is_lua(file)) {
                let compiled = lua
                    .load(text.as_str())
                    .set_name(format!("@{file}"))
                    .set_mode(ChunkMode::Text)
                    .into_function();
                match compiled {
                    Ok(_) => {
                        warnings.extend(source_check::missing_callbacks(text).into_iter().map(
                            |line| {
                                format!(
                                    "{file}:{line}: pass on_exit to zeno.exec in a zeno.on listener"
                                )
                            },
                        ));
                        warnings.extend(source_check::paths_as_cwd(text).into_iter().map(|line| {
                            format!(
                                "{file}:{line}: a path alone as `cwd` means this machine, wherever \
                                 the file is: give `cwd` the file itself"
                            )
                        }));
                    }
                    Err(error) => errors.push(describe(&error)),
                }
            }
        }
        Err(error) => errors.push(describe(&error)),
    }

    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let mut runtime = Runtime::new(
        Box::new(RecordingHost::refusing()),
        clock,
        Box::new(MemoryStore::new()),
        Limits::default(),
    );
    // The reports say everything a person needs, so the records stay out of the run log.
    let _records = runtime.capture_log();
    let reports = runtime.load(std::slice::from_ref(source), &crate::host::Settings::default());
    let loaded = match reports.first().map(|report| &report.outcome) {
        Some(LoadOutcome::Loaded { .. }) => true,
        Some(LoadOutcome::Failed { error }) => {
            if !errors.contains(error) {
                errors.push(error.clone());
            }
            false
        }
        Some(LoadOutcome::NotLoaded(reason)) => {
            errors.push(format!(
                "the plugin was not loaded: {}. {}",
                reason.as_str(),
                reason.explained(source.id())
            ));
            false
        }
        None => false,
    };
    let mut types = Vec::new();
    let read = if loaded { runtime.pane_types().unwrap_or_default() } else { Vec::new() };
    for (file, read) in pane_type::files(source).into_values().zip(read) {
        let file = file.path();
        match read.read {
            Ok(said) => {
                let text = said.program.is_none().then(|| source.files[file].as_str());
                warnings.extend(warnings_of(file, text, &said.declaration));
                warnings.extend(
                    said.program.and_then(|program| elsewhere(file, &said.declaration, &program)),
                );
                let content = said.declaration.content.as_str();
                types.push(CheckedType { name: read.name, content, file: file.to_string() });
            }
            Err(error) if errors.contains(&error) => {}
            Err(error) => errors.push(error),
        }
    }
    Checked {
        types,
        plugin: source.id().to_string(),
        version: source.manifest.version.clone(),
        status: runtime.status().into_iter().find(|status| loaded && status.plugin == *source.id()),
        errors,
        warnings,
    }
}

/// What is likely wrong in the file of a type that can be read. `text` is there when it is Lua.
fn warnings_of(file: &str, text: Option<&str>, declaration: &Declaration) -> Vec<String> {
    let declared: Vec<_> = declaration.fields.iter().map(|field| field.name.as_str()).collect();
    let undeclared = source_check::undeclared_fields(text.unwrap_or_default(), &declared)
        .into_iter()
        .map(|(line, name)| {
            format!("{file}:{line}: `fields` declares no `{name}`, so using it raises")
        });
    let hidden = declaration.keys.iter().filter_map(|key| {
        let used_for = use_of_key(Chord::parse(key).ok()?)?;
        Some(format!(
            "{file}: `keys[\"{key}\"]` never runs unless the person rebinds it: Zeno uses the key \
             for {used_for}"
        ))
    });
    undeclared.chain(hidden).collect()
}

/// A program in the plugin's directory is only where that directory is.
fn elsewhere(file: &str, declaration: &Declaration, program: &ProgramFile) -> Option<String> {
    let is_beside =
        program.command[0].starts_with("./") && declaration.run_on != ActionRunOn::Workstation;
    is_beside.then(|| {
        format!(
            "{file}: only a pane on your own Mac finds `{}`, since the plugin's directory is \
             there: put the program on the `PATH` of the other machines, or set `run_on = \
             \"workstation\"`",
            program.command[0]
        )
    })
}

/// What Zeno's default keymap does with `chord`, which it is asked about before a pane's type.
fn use_of_key(chord: Chord) -> Option<String> {
    let action = Bindings::default()
        .all()
        .find(|(action, bound)| *bound == Some(chord) && action.hides_chord_from_panes());
    let action = action.map(|(action, _)| format!("`{}`", action.catalog_id()));
    action.or_else(|| {
        let edits = TEXT_EDITING
            .iter()
            .find(|(key, modifiers, ..)| Chord::new(*key, *modifiers) == chord)?;
        Some(edits.3.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::check;
    use crate::loader::PluginSource;

    #[test]
    fn a_listener_exec_without_on_exit_warns_at_its_file_and_line() {
        let source = PluginSource::user(&[
            ("init.lua", "require('listeners')"),
            (
                "listeners.lua",
                r#"
zeno.on("resync", { name = "probe" }, function()
    if true then
        zeno.exec(
            {"tool"}
        )
    end
    zeno.exec({"tool"}, nil)
    zeno.exec {"tool"}
    zeno.exec({"tool"}, { env = { on_exit = "an environment variable" }; cwd = "/" })
    zeno.exec({"tool"}, { on_exit = nil })
    zeno.exec({"tool"}, { ["on_exit"] = function() end, timeout_ms = 1 })
    zeno.exec({"tool"}, { on_exit = function() end })
    local options = { on_exit = function() end }
    zeno.exec({"tool"}, options)
    local key = "on_exit"
    zeno.exec({"tool"}, {[key] = function() end})
    local code = [==[ zeno.exec({"in a string"}) ]==]
    local more_code = "zeno.exec({'in a quoted string'})"
    --[=[ zeno.exec({"in a comment"}) ]=]
    -- zeno.exec({"in a line comment"})
    local function later() zeno.exec({"inside another function"}) end
end)
zeno.action('runs', { title = 'Runs' }, function()
    zeno.exec({"tool"})
end)
"#,
            ),
        ])
        .unwrap();
        let checked = check(&source);
        assert!(checked.ok(), "{checked:?}");
        let expected = [4, 8, 9, 10, 11].map(|line| {
            format!("listeners.lua:{line}: pass on_exit to zeno.exec in a zeno.on listener")
        });
        assert_eq!(checked.warnings, expected);
        assert_eq!(checked.to_json()["warnings"], serde_json::json!(expected));
        assert!(checked.render().contains("warning: listeners.lua:4:"));
        assert!(checked.render().ends_with("\nok\n"));
    }

    #[test]
    fn a_single_expression_can_supply_both_exec_arguments() {
        let source = PluginSource::user(&[(
            "init.lua",
            r#"
local function job(_) return {"tool"}, { on_exit = function() end } end
zeno.on("resync", function(...)
    zeno.exec(job())
    zeno.exec(...)
    zeno.exec(table.unpack({job()}))
    zeno.exec(job "tool")
    zeno.exec(job {})
    zeno.exec((job()))
end)
"#,
        )])
        .unwrap();
        let checked = check(&source);
        assert!(checked.ok(), "{checked:?}");
        assert_eq!(
            checked.warnings,
            ["init.lua:9: pass on_exit to zeno.exec in a zeno.on listener"]
        );
    }

    #[test]
    fn a_pane_type_is_read_and_what_is_likely_wrong_in_it_is_named() {
        let source = PluginSource::user(&[
            (
                "panes/browser.lua",
                r#"
local function run(view)
    zeno.exec({"git"}, { cwd = view.fields.root.path, on_exit = function() end })
    zeno.exec({"git"}, { on_exit = function() end, cwd = view.fields.root })
    other.view.fields.none = view.fields["computed"]
end
return {
    content = "shell",
    fields = { root = { type = "file", optional = true } },
    keys = {
        ["cmd+d"] = run,
        ["cmd+left"] = run,
        ["cmd+ctrl+opt+j"] = function(view) view.fields.rot = nil end,
        -- Zeno has these, for a message box and a web page alone.
        ["cmd+enter"] = run,
        ["cmd+l"] = run,
    },
}
"#,
            ),
            ("panes/list.lua", "return { content = 'shell', draw = function() end }"),
            ("panes/typo.lua", "return { content = 'shell', }}"),
            (
                "panes/fruit.toml",
                "contract = '0.1'\ncontent = 'rows'\ncommand = ['./fruit']\nkeys.'cmd+d' = 'eat'",
            ),
        ])
        .unwrap();
        let checked = check(&source);
        assert_eq!(
            checked.warnings,
            [
                "panes/browser.lua:3: a path alone as `cwd` means this machine, wherever the file \
                 is: give `cwd` the file itself",
                "panes/browser.lua:13: `fields` declares no `rot`, so using it raises",
                "panes/browser.lua: `keys[\"cmd+d\"]` never runs unless the person rebinds it: Zeno \
                 uses the key for `core.split_right`",
                "panes/browser.lua: `keys[\"cmd+left\"]` never runs unless the person rebinds it: \
                 Zeno uses the key for moving to the start of the line",
                "panes/fruit.toml: `keys[\"cmd+d\"]` never runs unless the person rebinds it: Zeno \
                 uses the key for `core.split_right`",
                "panes/fruit.toml: only a pane on your own Mac finds `./fruit`, since the plugin's \
                 directory is there: put the program on the `PATH` of the other machines, or set \
                 `run_on = \"workstation\"`",
            ]
        );
        assert_eq!(checked.errors.len(), 2, "{:?}", checked.errors);
        assert!(checked.errors[0].contains("panes/typo.lua:1:"), "{:?}", checked.errors);
        assert!(checked.errors[1].contains("panes/list.lua: `draw`"), "{:?}", checked.errors);
        assert!(checked.render().contains("    user.browser (shell) in panes/browser.lua\n"));
        assert_eq!(checked.to_json()["pane_types"][0]["name"], "user.browser");
    }
}
