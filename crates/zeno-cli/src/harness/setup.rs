use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use serde_json::{Value, json};
use zeno_adapters::directory::Helper;
use zeno_detect::Source;

use super::{Installable, copies, helpers, installable, login, zeno_home};

pub(crate) fn agents(environment: &BTreeMap<String, String>) -> Result<Value, String> {
    let environment = local_environment(environment)?;
    let rows: Vec<_> =
        installable(&environment).iter().map(|adapter| describe(adapter, &environment)).collect();
    Ok(json!(rows))
}

pub(crate) fn install(id: &str, environment: &BTreeMap<String, String>) -> Result<Value, String> {
    let environment = local_environment(environment)?;
    let mut out = Vec::new();
    let mut errors = Vec::new();
    super::install(id, false, false, &environment, &mut out, &mut errors).map_err(|trouble| {
        let errors = String::from_utf8_lossy(&errors);
        format!("{}\n{}", trouble.detail(), errors.trim())
    })?;
    Ok(json!({"output": String::from_utf8_lossy(&out)}))
}

fn local_environment(
    inherited: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut environment = login::environment(inherited)?;
    environment.extend(
        inherited
            .iter()
            .filter(|(name, _)| name.starts_with("ZENO_"))
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    Ok(environment)
}

fn describe(adapter: &Installable, environment: &BTreeMap<String, String>) -> Value {
    let id = &adapter.id;
    let plan = adapter.found.adapter.plan(&adapter.found.directory);
    let installable = adapter.helper(Helper::Install).is_some() || !plan.commands.is_empty();
    let program = plan
        .commands
        .first()
        .and_then(|step| step.words.first())
        .map_or(id.as_str(), String::as_str);
    let found = environment.get("PATH").is_some_and(|paths| on_path(paths, program));
    let copy = found.then(|| inspect(adapter, environment)).flatten();
    let status = match (found, copy, installable) {
        (false, _, _) => "unavailable",
        (true, Some(copies::Copy::Matches), _) => "installed",
        (true, Some(copies::Copy::Differs), _) => "outdated",
        (true, _, false) => "manual",
        (true, Some(copies::Copy::None), true) => "missing",
        (true, None, true) => "unknown",
    };
    json!({"id": id, "name": adapter.name(), "found": found, "status": status,
        "manualInstructions": (!installable).then(|| plan.then.join("\n"))})
}

fn on_path(paths: &str, program: &str) -> bool {
    std::env::split_paths(paths).any(|path| {
        path.join(program)
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    })
}

fn inspect(adapter: &Installable, environment: &BTreeMap<String, String>) -> Option<copies::Copy> {
    let id = adapter.id.as_str();
    let directory = &adapter.found.directory;
    if matches!(adapter.found.source, Source::Shipped(_)) {
        // Shipped adapters can inspect plugin registration even when the harness keeps no copy.
        let helper = adapter.helper(Helper::Differs).or_else(|| {
            let status = directory.join("helpers/status");
            status.is_file().then_some(status)
        });
        if let Some(helper) = helper {
            return helpers::probe_copy(id, &adapter.found, &helper, environment).ok();
        }
    }
    let saved = copies::read(Path::new(&zeno_home(environment)?), id)?;
    (saved.directory == *directory
        && zeno_adapters::directory::revision(directory)
            .is_ok_and(|current| current == saved.fingerprint))
    .then_some(saved.copy)
}
