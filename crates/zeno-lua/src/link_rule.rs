use mlua::{Function, Lua, MultiValue, Value};
use regex_syntax::ast::{ErrorKind, parse::Parser};
use zeno_core::link_rules::{LinkRule, PluginLayer, PluginLinkRule, Target};
use zeno_core::overlay::{
    self, Context, DraftAnchor, DraftCard, DraftLinkPreview, Limits, PreviewLoad, RejectionCode,
    Scope,
};

use crate::breaker::Breaker;
use crate::convert::lua_to_json;
use crate::given::GivenTable;
use crate::host::Json;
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

/// The function that loads one rule's card while the pointer rests on a match.
pub(crate) struct Loader {
    pub(crate) rule: String,
    pub(crate) at: String,
    pub(crate) func: Function,
    pub(crate) breaker: Breaker,
}

pub(crate) fn parse(
    lua: &Lua,
    plugin: &str,
    source: Layer,
    workstation: bool,
    value: Value,
) -> Result<(PluginLinkRule, Option<Function>), String> {
    let Value::Table(spec) = value else {
        return Err("zeno.link_rule needs a table".to_string());
    };
    let spec = GivenTable::of(&spec);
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
    let priority = match spec.get::<Value>("priority").map_err(|_| invalid("invalid priority"))? {
        Value::Nil => 100,
        Value::Integer(priority) => priority,
        _ => return Err(invalid("priority must be an integer")),
    };
    let preview = spec.get::<Value>("preview").map_err(|_| invalid("invalid preview"))?;
    let (line, overlay, loader) = match preview {
        Value::Table(_) | Value::Function(_) => {
            let (draft, loader) = draft_preview(lua, preview).map_err(|why| invalid(&why))?;
            let context = Context {
                scope: Scope::LinkRule,
                features: overlay::RUNTIME,
                limits: &Limits::default(),
            };
            let preview = overlay::validate_link_preview(&draft, &context)
                .map_err(|why| invalid(&why.reason))?;
            (None, Some(preview), loader)
        }
        _ => (read("preview")?, None, None),
    };
    let mut rule = LinkRule::new(
        read("pattern")?.ok_or_else(|| invalid("pattern is required"))?,
        read("url")?,
        read("action")?,
        line,
    )
    .map_err(invalid)?;
    // Oniguruma also accepts constructs such as lookarounds and backreferences. Only reject
    // errors shared by both dialects here, where no renderer is available.
    if let Err(error) = Parser::new().parse(&rule.pattern) {
        let invalid_in_both = match error.kind() {
            ErrorKind::ClassUnclosed | ErrorKind::GroupUnclosed | ErrorKind::GroupUnopened => true,
            ErrorKind::RepetitionMissing => {
                // Oniguruma can read an opening brace as a literal.
                matches!(
                    rule.pattern.as_bytes().get(error.span().start.offset),
                    Some(b'*' | b'+' | b'?')
                )
            }
            _ => false,
        };
        if invalid_in_both {
            return Err(invalid(&format!("invalid pattern {:?}: {}", rule.pattern, error.kind())));
        }
    }
    rule.overlay = overlay;
    Ok((PluginLinkRule { plugin: plugin.to_string(), layer, id, priority, rule }, loader))
}

/// The preview a rule declares as a function, or as a table that may hold one in `load`.
fn draft_preview(
    lua: &Lua,
    preview: Value,
) -> Result<(DraftLinkPreview, Option<Function>), String> {
    let unreadable = |_| "invalid overlay preview".to_string();
    let spec = match preview {
        Value::Function(load) => {
            let draft = DraftLinkPreview { overlay: matched_text_card(), ..Default::default() };
            return Ok((draft.loading(PreviewLoad::DEFAULT_CACHE_MS), Some(load)));
        }
        Value::Table(spec) => GivenTable::of(&spec),
        _ => return Err("preview must be a string, a table or a function".to_string()),
    };
    let load = match spec.get::<Value>("load").map_err(unreadable)? {
        Value::Nil => None,
        Value::Function(load) => Some(load),
        _ => return Err("preview.load must be a function".to_string()),
    };
    let cache_ms = match spec.get::<Value>("cache_ms").map_err(unreadable)? {
        Value::Nil => None,
        Value::Integer(cache_ms) => Some(
            u32::try_from(cache_ms)
                .ok()
                .filter(|ms| *ms <= PreviewLoad::MAX_CACHE_MS)
                .ok_or(format!("preview.cache_ms is 0 to {}", PreviewLoad::MAX_CACHE_MS))?,
        ),
        _ => return Err("preview.cache_ms must be an integer".to_string()),
    };
    if load.is_none() && cache_ms.is_some() {
        return Err("preview.cache_ms needs preview.load".to_string());
    }
    let written = lua.create_table().map_err(unreadable)?;
    for pair in spec.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(unreadable)?;
        let host_side = matches!(&key, Value::String(key)
            if matches!(&*key.as_bytes(), b"load" | b"cache_ms"));
        if !host_side {
            written.raw_set(key, value).map_err(unreadable)?;
        }
    }
    let has_overlay = written.contains_key("overlay").map_err(unreadable)?;
    let mut draft = if GivenTable::of(&written).is_empty() {
        DraftLinkPreview::default()
    } else {
        let json = lua_to_json(&Value::Table(written))
            .map_err(|_| "invalid overlay preview".to_string())?;
        serde_json::from_value(json).map_err(|_| "invalid overlay preview".to_string())?
    };
    if load.is_none() {
        return Ok((draft, None));
    }
    if !has_overlay {
        draft.overlay = matched_text_card();
    }
    Ok((draft.loading(cache_ms.unwrap_or(PreviewLoad::DEFAULT_CACHE_MS)), load))
}

fn matched_text_card() -> overlay::Draft {
    overlay::Draft {
        at: DraftAnchor {
            role: overlay::Role::TerminalMatch.name().to_string(),
            side: Some(overlay::Side::Above.name().to_string()),
            ..DraftAnchor::default()
        },
        card: Some(DraftCard { title: Some("$0".to_string()), ..DraftCard::default() }),
        ..overlay::Draft::default()
    }
}

/// The card a loader returned, as the JSON its answer carries, or none for nil.
///
/// The error never quotes the card: a field can hold a capture, and the error reaches the run log
/// of a window whose person only moved the pointer.
pub(crate) fn returned_card(
    values: &MultiValue,
    max_card_bytes: usize,
) -> Result<Option<Json>, String> {
    const NOT_A_CARD: &str = "The preview returned something Zeno cannot show. A loaded card is a \
        table with a title or a body, only the fields of a card, and no actions, choices or \
        composer.";
    let value = match values.front() {
        None | Some(Value::Nil) => return Ok(None),
        Some(value) => value,
    };
    let json = lua_to_json(value).map_err(|_| NOT_A_CARD)?;
    let draft: DraftCard = serde_json::from_value(json.clone()).map_err(|_| NOT_A_CARD)?;
    match overlay::validate_loaded_card(&draft, max_card_bytes) {
        Ok(_) => Ok(Some(json)),
        Err(why) if why.code == RejectionCode::Limit => {
            Err(format!("The preview returned a card past max_card_bytes {max_card_bytes}."))
        }
        Err(_) => Err(NOT_A_CARD.to_string()),
    }
}

fn string(spec: &GivenTable, key: &str) -> Result<Option<String>, String> {
    match spec.get::<Value>(key) {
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
