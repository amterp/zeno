use std::collections::{BTreeMap, BTreeSet};

use zeno_core::composition::FontSizes;
use zeno_core::input::{Action, Chord};

#[derive(Default)]
pub(super) struct Shortcuts {
    bindings: BTreeMap<Chord, (usize, Option<Binding>)>,
    last_chord: Option<Chord>,
    order: usize,
    skipped: usize,
}

struct Binding {
    chord: String,
    action: Action,
    resize_points: Option<u16>,
}

impl Shortcuts {
    pub(super) fn apply(&mut self, value: &str) {
        if value == "clear" {
            self.bindings.clear();
            self.last_chord = None;
            self.skipped = 1;
            return;
        }
        if value.is_empty() {
            *self = Self::default();
            return;
        }
        let Some((trigger, action)) = split_binding(value) else {
            self.skipped += 1;
            self.last_chord = None;
            return;
        };
        if trigger == "chain" {
            if let Some(chord) = self.last_chord
                && let Some((_, binding)) = self.bindings.get_mut(&chord)
            {
                *binding = None;
            } else {
                self.skipped += 1;
            }
            return;
        }
        let (prefixes, trigger) = strip_prefixes(trigger);
        let Some((chord, parsed)) = translate_trigger(trigger) else {
            self.skipped += 1;
            self.last_chord = None;
            return;
        };
        self.last_chord = Some(parsed);
        let binding = if prefixes {
            None
        } else {
            translate_action(action).map(|(action, resize_points)| Binding {
                chord,
                action,
                resize_points,
            })
        };
        self.order += 1;
        self.bindings.insert(parsed, (self.order, binding));
    }

    pub(super) fn finish(self) -> (BTreeMap<String, String>, Option<u16>, usize) {
        let mut skipped = self.skipped;
        let mut bindings: Vec<_> = self.bindings.into_values().collect();
        bindings.sort_unstable_by_key(|(order, _)| std::cmp::Reverse(*order));
        let mut actions = BTreeSet::new();
        let mut resize = Vec::new();
        let mut keymap = BTreeMap::new();
        for (_, binding) in bindings {
            match binding {
                Some(binding) if actions.insert(binding.action.as_str()) => {
                    if let Some(points) = binding.resize_points {
                        resize.push((binding, points));
                    } else {
                        keymap.insert(binding.action.catalog_id(), binding.chord);
                    }
                }
                _ => skipped += 1,
            }
        }
        // Zeno uses one distance for every resize direction.
        let resize_step_points = resize.first().map(|(_, points)| *points);
        if resize.iter().all(|(_, points)| Some(*points) == resize_step_points) {
            keymap.extend(
                resize.into_iter().map(|(binding, _)| (binding.action.catalog_id(), binding.chord)),
            );
            (keymap, resize_step_points, skipped)
        } else {
            (keymap, None, skipped + resize.len())
        }
    }
}

fn split_binding(value: &str) -> Option<(&str, &str)> {
    let (mut trigger, mut action) = value.split_once('=')?;
    if let Some(after_equal_key) = action.strip_prefix('=') {
        trigger = &value[..=trigger.len()];
        action = after_equal_key;
    }
    Some((trigger.trim(), action.trim()))
}

fn strip_prefixes(mut trigger: &str) -> (bool, &str) {
    let mut prefixed = false;
    while let Some((prefix, rest)) = trigger.split_once(':') {
        if !matches!(prefix, "all" | "global" | "unconsumed" | "performable") {
            break;
        }
        prefixed = true;
        trigger = rest;
    }
    (prefixed, trigger)
}

fn translate_trigger(trigger: &str) -> Option<(String, Chord)> {
    let (modifiers, key) = trigger
        .rsplit_once('+')
        .map_or(("", trigger), |(modifiers, key)| (&trigger[..=modifiers.len()], key));
    let key = key.to_ascii_lowercase();
    let key = match key.as_str() {
        "apostrophe" => "quote",
        "grave_accent" => "backquote",
        "left_bracket" => "bracketleft",
        "right_bracket" => "bracketright",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        key => key,
    };
    let chord = format!("{modifiers}{}", key.replace('_', ""));
    let parsed = Chord::parse(&chord).ok()?;
    let key = parsed.key.as_str();
    // Only import keys AppKit can put on a Zeno menu item.
    if key.starts_with("Key")
        || key.starts_with("Digit")
        || key
            .strip_prefix('F')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=15).contains(&number))
        || matches!(
            key,
            "ArrowUp"
                | "ArrowDown"
                | "ArrowLeft"
                | "ArrowRight"
                | "Enter"
                | "Tab"
                | "Space"
                | "Escape"
                | "Backspace"
                | "Delete"
                | "Home"
                | "End"
                | "PageUp"
                | "PageDown"
                | "BracketLeft"
                | "BracketRight"
                | "Comma"
                | "Period"
                | "Slash"
                | "Semicolon"
                | "Quote"
                | "Minus"
                | "Equal"
                | "Backslash"
                | "Backquote"
        )
    {
        Some((chord, parsed))
    } else {
        None
    }
}

fn translate_action(value: &str) -> Option<(Action, Option<u16>)> {
    let (action, argument) =
        value.split_once(':').map_or((value, ""), |(action, argument)| (action, argument));
    let mut resize_points = None;
    let name = match (action, argument) {
        ("new_split", "left") => "split_left",
        ("new_split", "right") => "split_right",
        ("new_split", "up") => "split_up",
        ("new_split", "down") => "split_down",
        ("goto_split", "left") => "focus_left",
        ("goto_split", "right") => "focus_right",
        ("goto_split", "up") => "focus_up",
        ("goto_split", "down") => "focus_down",
        ("goto_split", "next") => "next_pane",
        ("goto_split", "previous") => "previous_pane",
        ("resize_split", argument) => {
            let (direction, amount) = argument.split_once(',')?;
            resize_points = amount.trim().parse::<u16>().ok().filter(|points| *points > 0);
            resize_points?;
            match direction {
                "left" => "resize_left",
                "right" => "resize_right",
                "up" => "resize_up",
                "down" => "resize_down",
                _ => return None,
            }
        }
        ("toggle_split_zoom", "") => "zoom",
        ("equalize_splits", "") => "equalize_panes",
        ("close_surface", "") => "close_pane",
        ("close_tab", "" | "this") => "close_tab",
        ("prompt_surface_title", "") => "rename_pane",
        ("prompt_tab_title", "") => "rename_tab",
        ("start_search", "") => "find",
        ("navigate_search", "next") => "find_next",
        ("navigate_search", "previous") => "find_previous",
        ("jump_to_prompt", "1") => "jump_to_next_prompt",
        ("jump_to_prompt", "-1") => "jump_to_previous_prompt",
        ("reset", "") => "reset_terminal",
        ("increase_font_size" | "decrease_font_size", amount)
            if amount.parse::<f64>().ok() == Some(f64::from(FontSizes::STEP)) =>
        {
            action
        }
        (
            "new_window" | "close_window" | "new_tab" | "previous_tab" | "next_tab"
            | "scroll_to_top" | "scroll_to_bottom" | "scroll_page_up" | "scroll_page_down"
            | "select_all" | "clear_screen" | "reset_font_size" | "reload_config",
            "",
        ) => action,
        _ => return None,
    };
    Action::parse(name).map(|action| (action, resize_points))
}
