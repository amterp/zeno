use std::collections::BTreeSet;
use std::path::Path;

use toml::{Table, Value};

use crate::schedule::{Cron, check_command, check_id};

use super::{Config, known_keys, ordinal, string, strings};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSchedule {
    pub id: String,
    pub cron: String,
    pub command: Vec<String>,
    pub cwd: Option<String>,
    pub catch_up_ms: u64,
    pub daemons: Vec<String>,
    pub enabled: bool,
}

const KEYS: [&str; 8] =
    ["id", "cron", "command", "cwd", "catch_up", "daemon", "daemons", "enabled"];

pub(super) fn read(root: &Table) -> Result<Vec<ConfigSchedule>, String> {
    let Some(value) = root.get("schedule") else { return Ok(Vec::new()) };
    let entries = value
        .as_array()
        .ok_or_else(|| "Write each schedule as its own `[[schedule]]` block.".to_string())?;
    let mut ids = BTreeSet::new();
    let mut schedules = Vec::with_capacity(entries.len());
    for (index, value) in entries.iter().enumerate() {
        let where_ = format!("the {} `[[schedule]]` block", ordinal(index));
        let block = value.as_table().ok_or_else(|| format!("{where_} must be a table"))?;
        let schedule = read_block(block, &where_)?;
        if !ids.insert(schedule.id.clone()) {
            return Err(format!("two `[[schedule]]` blocks have the id `{}`", schedule.id));
        }
        schedules.push(schedule);
    }
    Ok(schedules)
}

fn read_block(block: &Table, where_: &str) -> Result<ConfigSchedule, String> {
    known_keys(block.keys(), &KEYS, where_)?;
    let required =
        |key| string(block, key, where_)?.ok_or_else(|| format!("{where_} needs `{key}`"));
    let invalid = |key, why: String| format!("{where_} has an invalid `{key}`: {why}");
    let id = required("id")?;
    check_id(&id).map_err(|why| invalid("id", why))?;
    let cron = required("cron")?;
    Cron::parse(&cron).map_err(|why| invalid("cron", why))?;
    let command = strings(block, "command", where_)?.unwrap_or_default();
    check_command(&command).map_err(|why| invalid("command", why))?;
    let cwd = string(block, "cwd", where_)?;
    if let Some(cwd) = &cwd
        && (cwd.contains('\0') || !(Path::new(cwd).is_absolute() || cwd.starts_with("~/")))
    {
        return Err(invalid("cwd", "use an absolute path or start it with `~/`".into()));
    }
    let catch_up_ms = string(block, "catch_up", where_)?
        .map_or(Ok(0), |text| {
            let span = crate::duration::parse(&text)?;
            u64::try_from(span.as_millis()).map_err(|_| "the duration is too long".to_string())
        })
        .map_err(|why| invalid("catch_up", why))?;
    let daemons = match (string(block, "daemon", where_)?, strings(block, "daemons", where_)?) {
        (Some(_), Some(_)) => return Err(format!("{where_} must choose `daemon` or `daemons`")),
        (Some(daemon), None) => vec![daemon],
        (None, Some(daemons)) => daemons,
        (None, None) => vec!["local".into()],
    };
    if daemons.is_empty() || daemons.iter().any(|daemon| daemon.trim().is_empty()) {
        return Err(format!("{where_} needs at least one daemon name"));
    }
    let enabled = block
        .get("enabled")
        .map_or(Some(true), Value::as_bool)
        .ok_or_else(|| format!("`enabled` in {where_} must be true or false"))?;
    Ok(ConfigSchedule { id, cron, command, cwd, catch_up_ms, daemons, enabled })
}

pub(super) fn check_targets(config: &Config) -> Result<(), String> {
    for schedule in &config.schedules {
        for target in &schedule.daemons {
            if target == "local" || config.daemons.iter().any(|daemon| daemon.id.as_str() == target)
            {
                continue;
            }
            return Err(format!(
                "schedule `{}` names daemon `{target}`, which has no `[[daemon]]` block",
                schedule.id
            ));
        }
    }
    Ok(())
}
