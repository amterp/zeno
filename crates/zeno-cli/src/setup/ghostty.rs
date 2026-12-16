use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeno_core::config::{BUILT_IN_THEMES, Rgb};

mod keybinds;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Settings {
    pub font_family: Option<String>,
    pub font_size_points: Option<f64>,
    pub option_as_alt: Option<String>,
    pub scrollback_bytes: Option<i64>,
    pub theme: Option<String>,
    pub cursor_style: Option<String>,
    pub cursor_blink: Option<bool>,
    pub pane_padding_points: Option<u16>,
    pub hide_pointer_while_typing: Option<bool>,
    pub scroll_multiplier: Option<f64>,
    pub clipboard_write: Option<String>,
    #[serde(default)]
    pub colors: BTreeMap<String, String>,
    #[serde(default)]
    pub palette: BTreeMap<u8, String>,
    #[serde(default)]
    pub keymap: BTreeMap<String, String>,
    pub resize_step_points: Option<u16>,
    #[serde(default)]
    pub shell: BTreeMap<String, bool>,
}

impl Settings {
    fn rows(&self) -> Vec<Value> {
        let mut rows = Vec::new();
        let mut row = |title, parts: Vec<String>| {
            if !parts.is_empty() {
                rows.push(json!({"title": title, "detail": parts.join(", ")}));
            }
        };
        row(
            "Font",
            self.font_family
                .clone()
                .into_iter()
                .chain(self.font_size_points.map(|size| format!("{size} pt")))
                .collect(),
        );
        row(
            "Colors",
            self.theme
                .clone()
                .into_iter()
                .chain(count(self.colors.len(), "custom color", "custom colors"))
                .chain(count(self.palette.len(), "palette entry", "palette entries"))
                .collect(),
        );
        row(
            "Cursor",
            self.cursor_style
                .clone()
                .into_iter()
                .chain(
                    self.cursor_blink.map(|blink| if blink { "Blinking" } else { "Steady" }.into()),
                )
                .collect(),
        );
        row(
            "Terminal behavior",
            [
                ("Padding", self.pane_padding_points.is_some()),
                ("Pointer hiding", self.hide_pointer_while_typing.is_some()),
                ("Scrolling", self.scroll_multiplier.is_some()),
                ("Clipboard", self.clipboard_write.is_some()),
                ("Option as Alt", self.option_as_alt.is_some()),
                ("Output history", self.scrollback_bytes.is_some()),
                ("Shell integration", !self.shell.is_empty()),
            ]
            .into_iter()
            .filter(|(_, imported)| *imported)
            .map(|(label, _)| label.into())
            .collect(),
        );
        row(
            "Keyboard shortcuts",
            (!self.keymap.is_empty())
                .then(|| format!("{} ready to import", self.keymap.len()))
                .into_iter()
                .collect(),
        );
        rows
    }
}

fn count(amount: usize, singular: &str, plural: &str) -> Option<String> {
    (amount != 0).then(|| {
        let noun = if amount == 1 { singular } else { plural };
        format!("{amount} {noun}")
    })
}

pub(super) fn preview(environment: &BTreeMap<String, String>) -> Result<Value, String> {
    let home = environment.get("HOME").filter(|home| !home.is_empty()).ok_or("HOME is unset.")?;
    let home = Path::new(home);
    let xdg = environment
        .get("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map_or_else(|| home.join(".config"), PathBuf::from)
        .join("ghostty");
    let app_support = home.join("Library/Application Support/com.mitchellh.ghostty");
    let mut import = Import::default();
    for directory in [xdg, app_support] {
        for filename in ["config", "config.ghostty"] {
            import.read(&directory.join(filename), home, true)?;
        }
    }
    while let Some((path, optional)) = import.includes.pop_front() {
        import.read(&path, home, optional)?;
        if import.sources.len() > 128 {
            return Err("Ghostty config includes more than 128 files.".into());
        }
    }
    import.finish_settings();
    let (keymap, resize_step_points, skipped_shortcuts) = import.keybinds.finish();
    import.settings.keymap = keymap;
    import.settings.resize_step_points = resize_step_points;
    let (conflicts, skipped_palette) = super::check_preview(environment, &mut import.settings)?;
    let mut skipped: Vec<_> = import.skipped.into_iter().map(str::to_owned).collect();
    if skipped_palette {
        skipped.push("partial palette".into());
    }
    let skipped_shortcuts = skipped_shortcuts + conflicts;
    if skipped_shortcuts > 0 {
        skipped.push(format!(
            "{skipped_shortcuts} keyboard shortcut{}",
            if skipped_shortcuts == 1 { "" } else { "s" }
        ));
    }
    Ok(json!({
        "sources": import.sources,
        "rows": import.settings.rows(),
        "settings": import.settings,
        "skipped": skipped,
    }))
}

#[derive(Default)]
struct Import {
    sources: Vec<PathBuf>,
    included: BTreeSet<PathBuf>,
    includes: VecDeque<(PathBuf, bool)>,
    settings: Settings,
    skipped: BTreeSet<&'static str>,
    padding_x: Padding,
    padding_y: Padding,
    scroll_multipliers: Option<(f64, f64)>,
    keybinds: keybinds::Shortcuts,
    shell_integration_disabled: bool,
}

#[derive(Default)]
enum Padding {
    #[default]
    Default,
    Symmetric(u16),
    Unsupported,
}

impl Padding {
    fn parse(value: Option<&str>) -> Self {
        match value {
            None => Self::Default,
            Some(value) => symmetric_padding(value).map_or(Self::Unsupported, Self::Symmetric),
        }
    }

    fn points(&self) -> Option<u16> {
        match *self {
            Self::Default => Some(2),
            Self::Symmetric(points) => Some(points),
            Self::Unsupported => None,
        }
    }
}

impl Import {
    fn read(&mut self, path: &Path, home: &Path, optional: bool) -> Result<(), String> {
        let readable = |error| format!("Could not read {}: {error}", path.display());
        let resolved = match path.canonicalize() {
            Ok(resolved) => resolved,
            Err(error) if optional && error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(readable(error)),
        };
        if !self.included.insert(resolved.clone()) {
            return Ok(());
        }
        if !resolved.metadata().map_err(readable)?.is_file() {
            return Err(format!("{} is not a Ghostty config file.", path.display()));
        }
        let text = std::fs::read_to_string(resolved).map_err(readable)?;
        self.sources.push(path.to_owned());
        for (key, value) in entries(&text) {
            match (key, value) {
                ("config-file", "") => self.includes.clear(),
                ("config-file", include) => {
                    let (optional, include) =
                        include.strip_prefix('?').map_or((false, include), |path| (true, path));
                    let source = include.strip_prefix("~/").map_or_else(
                        || path.parent().unwrap_or(Path::new(".")).join(include),
                        |relative| home.join(relative),
                    );
                    self.includes.push_back((source, optional));
                }
                _ => self.apply(key, value),
            }
        }
        Ok(())
    }

    fn apply(&mut self, key: &str, value: &str) {
        let given = (!value.trim().is_empty()).then_some(value);
        match key {
            "font-family" => {
                if given.is_none() || self.settings.font_family.is_none() {
                    self.settings.font_family = given.map(str::to_owned);
                }
            }
            "window-padding-x" => self.padding_x = Padding::parse(given),
            "window-padding-y" => self.padding_y = Padding::parse(given),
            "palette" => self.apply_palette(given),
            "keybind" => self.keybinds.apply(value),
            _ => self.apply_setting(key, given),
        }
    }

    fn apply_setting(&mut self, key: &str, given: Option<&str>) {
        let (label, invalid) = match key {
            "font-size" => {
                self.settings.font_size_points = given
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|size| (1.0..=255.0).contains(size));
                ("Font size", self.settings.font_size_points.is_none())
            }
            "scrollback-limit" | "scrollback-limit-bytes" => {
                self.settings.scrollback_bytes =
                    given.and_then(|value| value.parse::<i64>().ok()).filter(|bytes| *bytes >= 0);
                ("Output history", self.settings.scrollback_bytes.is_none())
            }
            "macos-option-as-alt" => {
                self.settings.option_as_alt = given
                    .and_then(|value| match value {
                        "true" => Some("always"),
                        "false" => Some("never"),
                        "left" | "right" => Some(value),
                        _ => None,
                    })
                    .map(str::to_owned);
                ("Option as Alt", self.settings.option_as_alt.is_none())
            }
            "theme" => {
                self.settings.theme = given.and_then(built_in_name).map(str::to_owned);
                ("Theme", self.settings.theme.is_none())
            }
            "cursor-style" => {
                self.settings.cursor_style = given.and_then(|style| match style {
                    "block" | "bar" | "underline" => Some(style.into()),
                    "block_hollow" => Some("hollow".into()),
                    _ => None,
                });
                ("text cursor style", self.settings.cursor_style.is_none())
            }
            "cursor-style-blink" => {
                self.settings.cursor_blink = given.and_then(boolean);
                ("text cursor blink", self.settings.cursor_blink.is_none())
            }
            "mouse-hide-while-typing" => {
                self.settings.hide_pointer_while_typing = given.and_then(boolean);
                ("pointer hiding", self.settings.hide_pointer_while_typing.is_none())
            }
            "mouse-scroll-multiplier" => {
                self.scroll_multipliers = given.and_then(|value| {
                    scroll_multipliers(value, self.scroll_multipliers.unwrap_or((1.0, 3.0)))
                });
                ("scroll multiplier", self.scroll_multipliers.is_none())
            }
            "clipboard-write" => {
                self.settings.clipboard_write =
                    given.filter(|value| matches!(*value, "allow" | "deny")).map(str::to_owned);
                ("clipboard write policy", self.settings.clipboard_write.is_none())
            }
            "scrollback-limit-lines" => ("Output history in lines", true),
            "command" => ("shell command", true),
            "initial-command" => ("initial command", true),
            "shell-integration" => {
                self.shell_integration_disabled = given == Some("none");
                ("shell integration mode", given != Some("detect"))
            }
            "shell-integration-features" => {
                let unsupported = self.apply_shell_features(given);
                ("shell integration features", unsupported)
            }
            "background-opacity" | "background-opacity-cells" | "background-blur" => {
                ("background effects", true)
            }
            "clipboard-read" | "clipboard-write-limit-bytes" => ("clipboard settings", true),
            _ => {
                let Some((color, label)) = color_key(key) else { return };
                (label, self.apply_color(color, given))
            }
        };
        if invalid && given.is_some() {
            self.skipped.insert(label);
        } else {
            self.skipped.remove(label);
        }
    }

    fn apply_color(&mut self, color: &str, given: Option<&str>) -> bool {
        if let Some(rgb) = given.and_then(parse_color) {
            self.settings.colors.insert(color.into(), rgb);
            false
        } else {
            self.settings.colors.remove(color);
            true
        }
    }

    fn apply_palette(&mut self, given: Option<&str>) {
        let Some(value) = given else {
            self.settings.palette.clear();
            self.skipped.remove("palette entries");
            return;
        };
        if let Some((index, rgb)) = value.split_once('=')
            && let Some(index) = palette_index(index.trim()).filter(|index| *index < 16)
            && let Some(rgb) = parse_color(rgb.trim())
        {
            self.settings.palette.insert(index, rgb);
        } else {
            self.skipped.insert("palette entries");
        }
    }

    fn apply_shell_features(&mut self, given: Option<&str>) -> bool {
        let Some(value) = given else {
            self.settings.shell.clear();
            return false;
        };
        if let Some(enabled) = boolean(value) {
            self.settings.shell = BTreeMap::from([
                ("ssh_env".into(), enabled),
                ("ssh_terminfo".into(), enabled),
                ("sudo".into(), enabled),
            ]);
            return true;
        }
        let mut skipped = false;
        for feature in value.split(',').map(str::trim) {
            let (feature, enabled) =
                feature.strip_prefix("no-").map_or((feature, true), |name| (name, false));
            match feature {
                "ssh-env" => self.settings.shell.insert("ssh_env".into(), enabled),
                "ssh-terminfo" => self.settings.shell.insert("ssh_terminfo".into(), enabled),
                "sudo" => self.settings.shell.insert("sudo".into(), enabled),
                _ => {
                    skipped = true;
                    continue;
                }
            };
        }
        skipped
    }

    fn finish_settings(&mut self) {
        if self.shell_integration_disabled {
            self.settings.shell.clear();
        }
        self.finish_padding();
        if let Some((precision, discrete)) = self.scroll_multipliers {
            if precision.to_bits() == discrete.to_bits() {
                self.settings.scroll_multiplier = Some(precision);
            } else {
                self.skipped.insert("scroll multiplier");
            }
        }
    }

    fn finish_padding(&mut self) {
        if matches!((&self.padding_x, &self.padding_y), (Padding::Default, Padding::Default)) {
            return;
        }
        let x = self.padding_x.points();
        let y = self.padding_y.points();
        if x.is_some() && x == y {
            self.settings.pane_padding_points = x;
        } else {
            self.skipped.insert("window padding");
        }
    }
}

fn boolean(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn symmetric_padding(value: &str) -> Option<u16> {
    let (first, second) = value.split_once(',').unwrap_or((value, value));
    let points = first.trim().parse::<u16>().ok()?;
    (second.trim().parse().ok() == Some(points)).then_some(points)
}

fn scroll_multipliers(
    value: &str,
    (mut precision, mut discrete): (f64, f64),
) -> Option<(f64, f64)> {
    let multiplier = |number: &str| {
        number
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite() && *number > 0.0)
            .map(|number| number.clamp(0.01, 10_000.0))
    };
    if let Some(value) = multiplier(value) {
        return Some((value, value));
    }
    for part in value.split(',') {
        let (device, value) = part.trim().split_once(':')?;
        match device {
            "precision" => precision = multiplier(value)?,
            "discrete" => discrete = multiplier(value)?,
            _ => return None,
        }
    }
    Some((precision, discrete))
}

fn color_key(key: &str) -> Option<(&'static str, &'static str)> {
    Some(match key {
        "background" => ("background", "background color"),
        "foreground" => ("foreground", "foreground color"),
        "cursor-color" => ("cursor", "text cursor color"),
        "cursor-text" => ("cursor_text", "color under the text cursor"),
        "selection-background" => ("selection_background", "selection background color"),
        "selection-foreground" => ("selection_foreground", "selection foreground color"),
        "bold-color" => ("bold", "bold color"),
        "split-divider-color" => ("divider", "divider color"),
        _ => return None,
    })
}

fn parse_color(value: &str) -> Option<String> {
    let value = value.trim();
    let digits = value.strip_prefix('#').unwrap_or(value);
    let expanded;
    let value = if digits.len() == 3 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        expanded = digits.chars().flat_map(|digit| [digit; 2]).collect::<String>();
        &expanded
    } else {
        value
    };
    Rgb::parse(value).ok().map(|color| color.to_string())
}

fn palette_index(index: &str) -> Option<u8> {
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = index.strip_prefix(prefix) {
            return u8::from_str_radix(digits, radix).ok();
        }
    }
    index.parse().ok()
}

fn entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            let value = value.trim();
            (
                key.trim(),
                value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(value),
            )
        })
}

fn built_in_name(name: &str) -> Option<&'static str> {
    let name = name.to_lowercase().replace('é', "e").replace(' ', "-");
    BUILT_IN_THEMES.into_iter().find(|built_in| *built_in == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_explicit_ghostty_values_and_keeps_the_first_font_until_reset() {
        let mut import = Import::default();
        for (key, value) in entries(
            r#"
# font-size = 100
font-size = 14.5
font-family = Obsolete
font-family =
font-family = "SF Mono"
font-family = Menlo
macos-option-as-alt = true
scrollback-limit = 20000000
scrollback-limit-bytes = 25000000
theme = "Rosé Pine"
keybind = cmd+d=new_split:right
"#,
        ) {
            import.apply(key, value);
        }
        assert_eq!(
            import.settings,
            Settings {
                font_family: Some("SF Mono".into()),
                font_size_points: Some(14.5),
                option_as_alt: Some("always".into()),
                scrollback_bytes: Some(25_000_000),
                theme: Some("rose-pine".into()),
                ..Settings::default()
            }
        );
        assert!(import.skipped.is_empty());
        let (keymap, distance, skipped) = import.keybinds.finish();
        assert_eq!(keymap, BTreeMap::from([("core.split_right".into(), "cmd+d".into())]));
        assert_eq!((distance, skipped), (None, 0));
    }

    #[test]
    fn omits_settings_without_a_supported_assignment() {
        let mut import = Import::default();
        for (key, value) in
            entries("theme = light:day,dark:night\nfont-size = nan\nscrollback-limit = -2")
        {
            import.apply(key, value);
        }
        assert_eq!(import.settings, Settings::default());
        assert_eq!(import.skipped, BTreeSet::from(["Font size", "Output history", "Theme"]));
    }

    fn import(text: &str) -> Import {
        let mut import = Import::default();
        for (key, value) in entries(text) {
            import.apply(key, value);
        }
        import.finish_settings();
        import
    }

    #[test]
    fn translates_cursor_behavior_colors_and_palette_overrides() {
        let import = import(
            "
cursor-style = bar
cursor-style-blink = false
window-padding-x = 6, 6
window-padding-y = 6
mouse-hide-while-typing = true
mouse-scroll-multiplier = precision:2.5
mouse-scroll-multiplier = discrete:2.5
clipboard-write = deny
background = #123
foreground = 123ABC
cursor-color = #334455
cursor-text = #445566
selection-background = #556677
selection-foreground = #667788
bold-color = #778899
split-divider-color = #8899aa
palette = 0=#ff00ff
palette = 0x0F = #ee11EE
palette = 0 = #112233
",
        );
        let settings = import.settings;
        assert!(import.skipped.is_empty());
        assert_eq!(settings.cursor_style.as_deref(), Some("bar"));
        assert_eq!(settings.cursor_blink, Some(false));
        assert_eq!(settings.pane_padding_points, Some(6));
        assert_eq!(settings.hide_pointer_while_typing, Some(true));
        assert_eq!(settings.scroll_multiplier, Some(2.5));
        assert_eq!(settings.clipboard_write.as_deref(), Some("deny"));
        assert_eq!(
            settings
                .colors
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect::<BTreeMap<_, _>>(),
            BTreeMap::from([
                ("background", "#112233"),
                ("foreground", "#123abc"),
                ("cursor", "#334455"),
                ("cursor_text", "#445566"),
                ("selection_background", "#556677"),
                ("selection_foreground", "#667788"),
                ("bold", "#778899"),
                ("divider", "#8899aa"),
            ])
        );
        assert_eq!(
            settings.palette,
            BTreeMap::from([(0, "#112233".into()), (15, "#ee11ee".into())])
        );
    }

    #[test]
    fn skips_incompatible_values_and_respects_resets() {
        let import = import(
            "
cursor-style = blinking
cursor-style-blink = yes
window-padding-x = 6
window-padding-y = 6,7
mouse-hide-while-typing = sometimes
mouse-scroll-multiplier = precision:1,discrete:3
clipboard-write = ask
selection-background = cell-foreground
background = #gg0000
palette = 0=#ff00ff
palette =
palette = 22=#ff00ff
palette = 9=broken
bold-color = #010203
bold-color =
",
        );
        assert_eq!(import.settings, Settings::default());
        assert_eq!(
            import.skipped,
            BTreeSet::from([
                "text cursor style",
                "text cursor blink",
                "window padding",
                "pointer hiding",
                "scroll multiplier",
                "clipboard write policy",
                "selection background color",
                "background color",
                "palette entries",
            ])
        );
    }

    #[test]
    fn maps_plain_shortcuts_and_reports_unsupported_triggers_and_actions() {
        let import = import(
            "
keybind = super+d=new_split:right
keybind = super+shift+d=new_split:down
keybind = ctrl+arrow_up=goto_split:up
keybind = ctrl+shift+arrow_right=resize_split:right,20
keybind = ctrl+shift+arrow_left=resize_split:left,20
keybind = cmd+T=new_tab
keybind = cmd+w=close_surface
keybind = cmd+shift+enter=toggle_split_zoom
keybind = cmd+shift+==increase_font_size:1
keybind = cmd+minus=decrease_font_size:1
keybind = cmd+zero=reset_font_size
keybind = cmd+shift+comma=reload_config
keybind = global:ctrl+x=new_tab
keybind = ctrl+a>c=new_tab
keybind = table/ctrl+c=new_tab
keybind = ctrl+f16=new_tab
keybind = ctrl+k=close_tab:other
keybind = ctrl+s=new_split:auto
keybind = ctrl+minus=decrease_font_size:1.5
",
        );
        let (keymap, distance, skipped) = import.keybinds.finish();
        assert_eq!((distance, skipped), (Some(20), 7));
        assert_eq!(
            keymap
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect::<BTreeMap<_, _>>(),
            BTreeMap::from([
                ("core.split_right", "super+d"),
                ("core.split_down", "super+shift+d"),
                ("core.focus_up", "ctrl+arrowup"),
                ("core.resize_right", "ctrl+shift+arrowright"),
                ("core.resize_left", "ctrl+shift+arrowleft"),
                ("core.new_tab", "cmd+t"),
                ("core.close_pane", "cmd+w"),
                ("core.zoom", "cmd+shift+enter"),
                ("core.increase_font_size", "cmd+shift+="),
                ("core.decrease_font_size", "cmd+minus"),
                ("core.reset_font_size", "cmd+0"),
                ("core.reload_config", "cmd+shift+comma"),
            ])
        );
    }

    #[test]
    fn respects_replaced_chords_and_omits_incompatible_resize_steps() {
        let import = import(
            "
keybind = cmd+a=select_all
keybind = cmd+a=unbind
keybind = cmd+x=close_surface
keybind = super+y=close_surface
keybind = cmd+z=new_tab
keybind = chain=goto_split:left
keybind = cmd+l=resize_split:left,20
keybind = cmd+r=resize_split:right,30
",
        );
        let (keymap, distance, skipped) = import.keybinds.finish();
        assert_eq!((distance, skipped), (None, 5));
        assert_eq!(keymap, BTreeMap::from([("core.close_pane".into(), "super+y".into())]));
    }

    #[test]
    fn empty_keybind_restores_ghostty_defaults() {
        let import =
            import("keybind = cmd+x=close_surface\nkeybind = global:cmd+y=new_tab\nkeybind =\n");
        let (keymap, distance, skipped) = import.keybinds.finish();
        assert!(keymap.is_empty());
        assert_eq!((distance, skipped), (None, 0));
    }
}
