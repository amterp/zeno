use mlua::{Table, Value};
use zeno_core::link_rules::{LinkRule, PluginLayer, PluginLinkRule, Target};
use zeno_core::overlay::{self, Context, Limits, Scope};

use crate::convert::lua_to_json;

use crate::loader::Layer;
use crate::plugin::State;

pub(crate) fn layer(source: Layer) -> Option<PluginLayer> {
    match source {
        Layer::Package => Some(PluginLayer::Package),
        Layer::Local => Some(PluginLayer::Local),
        Layer::User => Some(PluginLayer::User),
        Layer::Builtin | Layer::Ephemeral => None,
    }
}

pub(crate) fn parse(
    plugin: &str,
    source: Layer,
    workstation: bool,
    value: Value,
) -> Result<PluginLinkRule, String> {
    let Value::Table(spec) = value else {
        return Err("zeno.link_rule needs a table".to_string());
    };
    let id = string(&spec, "id")?.ok_or("zeno.link_rule needs an id")?;
    if id.is_empty()
        || !id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
    {
        return Err("zeno.link_rule id must match [a-z0-9_-]+".to_string());
    }
    let label = format!("link rule `{id}`");
    let invalid = |why: &str| format!("{label} ({why})");
    let read = |key| string(&spec, key).map_err(|why| invalid(&why));
    if !workstation {
        return Err(invalid("custom link rules come from the workstation daemon"));
    }
    let layer = layer(source).ok_or_else(|| {
        invalid("register it in workstation init.lua, a local plugin, or a package plugin")
    })?;
    for pair in spec.pairs::<Value, Value>() {
        let (key, _) = pair.map_err(|_| invalid("could not read the fields"))?;
        let known = matches!(key, Value::String(key)
            if matches!(&*key.as_bytes(), b"id" | b"pattern" | b"priority" | b"url" | b"action" | b"preview"));
        if !known {
            return Err(invalid("unknown field"));
        }
    }
    let priority =
        match spec.raw_get::<Value>("priority").map_err(|_| invalid("invalid priority"))? {
            Value::Nil => 100,
            Value::Integer(priority) => priority,
            _ => return Err(invalid("priority must be an integer")),
        };
    let preview = spec.raw_get::<Value>("preview").map_err(|_| invalid("invalid preview"))?;
    let (line, overlay) = match preview {
        Value::Table(_) => {
            let json = lua_to_json(&preview).map_err(|_| invalid("invalid overlay preview"))?;
            let draft =
                serde_json::from_value(json).map_err(|_| invalid("invalid overlay preview"))?;
            let context = Context {
                scope: Scope::LinkRule,
                features: overlay::RUNTIME,
                limits: &Limits::default(),
            };
            let preview = overlay::validate_link_preview(&draft, &context)
                .map_err(|why| invalid(&why.reason))?;
            (None, Some(preview))
        }
        _ => (read("preview")?, None),
    };
    let mut rule = LinkRule::new(
        read("pattern")?.ok_or_else(|| invalid("pattern is required"))?,
        read("url")?,
        read("action")?,
        line,
    )
    .map_err(invalid)?;
    rule.overlay = overlay;
    Ok(PluginLinkRule { plugin: plugin.to_string(), layer, id, priority, rule })
}

fn string(spec: &Table, key: &str) -> Result<Option<String>, String> {
    match spec.raw_get::<Value>(key) {
        Ok(Value::String(value)) => value
            .to_str()
            .map(|text| Some(text.to_string()))
            .map_err(|_| format!("{key} must be UTF-8")),
        Ok(Value::Nil) => Ok(None),
        _ => Err(format!("{key} must be a string")),
    }
}

pub(crate) fn resolve_actions(state: &mut State) -> Result<(), String> {
    for rule in &mut state.link_rules {
        let Target::Action(action) = &mut rule.rule.target else { continue };
        let Some(registered) = state
            .actions
            .iter()
            .find(|registered| registered.spec.name == *action || registered.spec.id == *action)
        else {
            return Err(format!(
                "link rule `{}` names an action this plugin did not register",
                rule.id
            ));
        };
        action.clone_from(&registered.spec.id);
    }
    Ok(())
}
