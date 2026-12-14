//! What `muster plugin check` does (`docs/lua-plugins.md`, section 15.1): compile every file,
//! run `init.lua` against a host that refuses every intent, and say what it registered.

use std::sync::Arc;

use mlua::chunk::ChunkMode;

use crate::exec_check;
use crate::host::{Clock, FakeClock};
use crate::loader::PluginSource;
use crate::plugin::Limits;
use crate::runtime::{LoadOutcome, PluginStatus, Registered, Runtime, describe};
use crate::sandbox;
use crate::store::MemoryStore;
use crate::testing::RecordingHost;

#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub plugin: String,
    pub version: String,
    /// What the plugin registered, when `init.lua` ran to its end.
    pub status: Option<PluginStatus>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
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
        })
    }
}

pub fn check(source: &PluginSource) -> Checked {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    match sandbox::new_state(Limits::default().memory_bytes) {
        Ok(lua) => {
            for (file, text) in &source.files {
                let compiled = lua
                    .load(text.as_str())
                    .set_name(format!("@{file}"))
                    .set_mode(ChunkMode::Text)
                    .into_function();
                match compiled {
                    Ok(_) => {
                        warnings
                            .extend(exec_check::missing_callbacks(text).into_iter().map(|line| {
                            format!(
                                "{file}:{line}: pass on_exit to muster.exec in a muster.on listener"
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
    Checked {
        plugin: source.id().to_string(),
        version: source.manifest.version.clone(),
        status: runtime.status().into_iter().find(|status| loaded && status.plugin == *source.id()),
        errors,
        warnings,
    }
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
muster.on("resync", { name = "probe" }, function()
    if true then
        muster.exec(
            {"tool"}
        )
    end
    muster.exec({"tool"}, nil)
    muster.exec {"tool"}
    muster.exec({"tool"}, { env = { on_exit = "an environment variable" }; cwd = "/" })
    muster.exec({"tool"}, { on_exit = nil })
    muster.exec({"tool"}, { ["on_exit"] = function() end, timeout_ms = 1 })
    muster.exec({"tool"}, { on_exit = function() end })
    local options = { on_exit = function() end }
    muster.exec({"tool"}, options)
    local key = "on_exit"
    muster.exec({"tool"}, {[key] = function() end})
    local code = [==[ muster.exec({"in a string"}) ]==]
    local more_code = "muster.exec({'in a quoted string'})"
    --[=[ muster.exec({"in a comment"}) ]=]
    -- muster.exec({"in a line comment"})
    local function later() muster.exec({"inside another function"}) end
end)
muster.action('runs', { title = 'Runs' }, function()
    muster.exec({"tool"})
end)
"#,
            ),
        ])
        .unwrap();
        let checked = check(&source);
        assert!(checked.ok(), "{checked:?}");
        let expected = [4, 8, 9, 10, 11].map(|line| {
            format!("listeners.lua:{line}: pass on_exit to muster.exec in a muster.on listener")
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
muster.on("resync", function(...)
    muster.exec(job())
    muster.exec(...)
    muster.exec(table.unpack({job()}))
    muster.exec(job "tool")
    muster.exec(job {})
    muster.exec((job()))
end)
"#,
        )])
        .unwrap();
        let checked = check(&source);
        assert!(checked.ok(), "{checked:?}");
        assert_eq!(
            checked.warnings,
            ["init.lua:9: pass on_exit to muster.exec in a muster.on listener"]
        );
    }
}
