use crate::input::{Action, Binding, Chord};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuickTerminal {
    pub global_hotkey: Option<Chord>,
    pub height_fraction: f64,
    pub hide_on_focus_loss: bool,
    pub show_in_sidebar: bool,
}

impl Default for QuickTerminal {
    fn default() -> Self {
        Self {
            global_hotkey: None,
            height_fraction: 0.5,
            hide_on_focus_loss: true,
            show_in_sidebar: false,
        }
    }
}

pub(super) fn read(root: &toml::Table) -> Result<QuickTerminal, String> {
    const KEYS: [&str; 4] =
        ["global_hotkey", "height_fraction", "hide_on_focus_loss", "show_in_sidebar"];
    const TABLE: &str = "[quick_terminal]";
    let mut quick = QuickTerminal::default();
    let Some(table) = super::block(root, "quick_terminal", &KEYS)? else { return Ok(quick) };
    if let Some(value) = table.get("height_fraction") {
        let fraction = super::number(value, "height_fraction", TABLE)?;
        if !fraction.is_finite() || fraction <= 0.0 || fraction > 1.0 {
            return Err(format!(
                "{TABLE} height_fraction must be greater than zero and at most one"
            ));
        }
        quick.height_fraction = fraction;
    }
    for (name, setting) in [
        ("hide_on_focus_loss", &mut quick.hide_on_focus_loss),
        ("show_in_sidebar", &mut quick.show_in_sidebar),
    ] {
        if let Some(value) = table.get(name) {
            *setting =
                value.as_bool().ok_or_else(|| format!("{TABLE} {name} must be true or false"))?;
        }
    }
    if let Some(spelled) = super::string(&table, "global_hotkey", TABLE)? {
        let chord = super::global_keymap::parse_chord(&spelled)
            .map_err(|why| format!("{TABLE} global_hotkey {spelled:?} is invalid. {why}"))?;
        quick.global_hotkey = Some(chord);
    }
    Ok(quick)
}

pub(super) fn check_hotkey(config: &super::Config) -> Result<(), String> {
    let Some(chord) = config.quick_terminal.global_hotkey else { return Ok(()) };
    if let Some((action, _)) = config.global_keymap.iter().find(|(_, bound)| **bound == chord) {
        return Err(format!(
            "[quick_terminal] global_hotkey uses the same chord as [global_keymap] `{action}`."
        ));
    }
    if let Some((action, _)) = config
        .bindings
        .all()
        .find(|(action, bound)| *action != Action::ToggleQuickTerminal && *bound == Some(chord))
    {
        return Err(format!(
            "[quick_terminal] global_hotkey is already bound to {}",
            action.catalog_id(),
        ));
    }
    if config.input.text.contains_key(&Binding::new(chord.key, chord.modifiers))
        || config.bindings.plugins().any(|(_, bound)| bound == chord)
    {
        return Err("[quick_terminal] global_hotkey is already bound in the config".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::config::{QuickTerminal, parse};
    use crate::input::{Action, Chord};

    #[test]
    fn the_global_hotkey_and_roster_are_opt_in() {
        let defaults = parse("").unwrap();
        assert_eq!(defaults.quick_terminal, QuickTerminal::default());
        assert_eq!(defaults.bindings.chord(Action::ToggleQuickTerminal), None);
        let config = parse(
            r#"
            [quick_terminal]
            global_hotkey = "ctrl+shift+space"
            height_fraction = 0.4
            hide_on_focus_loss = false
            show_in_sidebar = true
            "#,
        )
        .unwrap();
        assert_eq!(
            config.quick_terminal,
            QuickTerminal {
                global_hotkey: Some(Chord::parse("ctrl+shift+space").unwrap()),
                height_fraction: 0.4,
                hide_on_focus_loss: false,
                show_in_sidebar: true,
            }
        );
    }

    #[test]
    fn a_global_hotkey_cannot_take_a_local_action_or_an_unmodified_key() {
        for invalid in [
            "global_hotkey = 'cmd+p'",
            "global_hotkey = 'shift+a'",
            "height_fraction = nan",
            "height_fraction = 0",
            "height_fraction = 1.01",
        ] {
            assert!(parse(&format!("[quick_terminal]\n{invalid}")).is_err(), "{invalid}");
        }
        assert!(
            parse("[quick_terminal]\nglobal_hotkey = 'ctrl+space'\n[text]\n'ctrl+space' = 'x'")
                .is_err()
        );
    }
}
