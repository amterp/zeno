use std::collections::{BTreeMap, BTreeSet};

use crate::input::{Chord, Modifiers};

pub(super) fn read(root: &toml::Table) -> Result<BTreeMap<String, Chord>, String> {
    const SECTION: &str = "global_keymap";
    let Some(value) = root.get(SECTION) else { return Ok(BTreeMap::new()) };
    let block = value.as_table().ok_or("[global_keymap] must be a table of actions")?;
    if block.get("bindings").is_some_and(|value| !value.is_table()) {
        return Err("Use [[keymap.bindings]] for action arguments. [global_keymap] takes only chord strings.".to_string());
    }
    let mut named = BTreeSet::new();
    let mut claimed = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    for (action, value) in super::flatten_keymap_entries(block) {
        if !named.insert(action.clone()) {
            return Err(format!(
                "[global_keymap] names `{action}` twice. Use either a quoted key or a dotted key."
            ));
        }
        super::resolve_keymap_entry(&action, SECTION)?;
        let spelled = value.as_str().ok_or_else(|| {
            format!("[global_keymap] `{action}` must be a string like \"ctrl+opt+n\"")
        })?;
        if spelled.trim().is_empty() {
            continue;
        }
        let chord = parse_chord(spelled).map_err(|why| {
            format!("[global_keymap] `{action}` has invalid chord {spelled:?}. {why}")
        })?;
        if let Some(other) = claimed.insert(chord, action.clone()) {
            return Err(format!(
                "[global_keymap] binds `{other}` and `{action}` to the same chord ({spelled:?})."
            ));
        }
        bindings.insert(action, chord);
    }
    Ok(bindings)
}

pub(super) fn parse_chord(spelled: &str) -> Result<Chord, String> {
    let chord = Chord::parse(spelled)?;
    if chord.modifiers == Modifiers::NONE || chord.modifiers == Modifiers::SHIFT {
        return Err("A global shortcut requires Command, Control, or Option.".to_string());
    }
    if !chord.key.has_macos_keycode() {
        return Err(format!("macOS has no virtual key for `{}`.", chord.key.as_str()));
    }
    Ok(chord)
}
