use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};
use zeno_core::config::{self, BUILT_IN_THEMES, Surroundings};

use crate::package::config_file::{ConfigFile, location};

mod ghostty;

pub(crate) fn run(
    args: &[String],
    environment: &BTreeMap<String, String>,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let result = match args {
        [verb] if verb == "themes" => Ok(themes(environment)),
        [verb] if verb == "ghostty" => ghostty::preview(environment),
        [verb] if verb == "agents" => crate::harness::setup::agents(environment),
        [verb, name] if verb == "install" => crate::harness::setup::install(name, environment),
        [verb, name] if verb == "theme" => write_settings(
            environment,
            &ghostty::Settings { theme: Some(name.clone()), ..Default::default() },
        ),
        [verb, settings] if verb == "import" => serde_json::from_str(settings)
            .map_err(|error| error.to_string())
            .and_then(|settings| write_settings(environment, &settings)),
        _ => Err("This command is used by Set Up Zeno.".into()),
    };
    match result {
        Ok(answer) => {
            let _ = writeln!(out, "{answer}");
            0
        }
        Err(error) => {
            let _ = writeln!(errors, "{error}");
            1
        }
    }
}

fn themes(environment: &BTreeMap<String, String>) -> Value {
    let home = crate::environment::zeno_home(environment).map(PathBuf::from);
    let around = surroundings(environment, home.as_deref());
    let selected = match location(environment).map(|path| config::read(&path, &around).config) {
        Some(Ok(config)) => config.theme.unwrap_or_else(|| BUILT_IN_THEMES[0].into()),
        Some(Err(config::ReadError::Root(error)))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            BUILT_IN_THEMES[0].into()
        }
        _ => String::new(),
    };
    let mut previews = Vec::new();
    for name in BUILT_IN_THEMES {
        let appearance = config::parse_with_theme(&format!("theme = \"{name}\""), |name| {
            config::find_theme(name, home.as_deref())?
                .ok_or_else(|| format!("Could not find {name}."))
        })
        .map(|config| config.appearance);
        let Ok(appearance) = appearance else {
            previews.push(json!({"id": name, "problem": appearance.unwrap_err()}));
            continue;
        };
        let colors = appearance.colors;
        let sidebar = appearance.chrome.sidebar;
        let hex = |color: Option<config::Rgb>| color.map(|color| color.to_string());
        previews.push(json!({
            "id": name,
            "dark": appearance.dark,
            "background": hex(colors.background),
            "foreground": hex(colors.foreground),
            "accent": hex(sidebar.accent.or(colors.focus_ring)),
            "sidebar": hex(sidebar.background),
            "raised": hex(sidebar.raised),
            "palette": colors.palette.iter().flatten().map(ToString::to_string)
                .collect::<Vec<_>>(),
        }));
    }
    json!({ "selected": selected, "previews": previews })
}

fn surroundings<'a>(
    environment: &'a BTreeMap<String, String>,
    home: Option<&'a Path>,
) -> Surroundings<'a> {
    Surroundings {
        zeno_home: home,
        home: environment.get("HOME").filter(|home| !home.is_empty()).map(Path::new),
        built_in_plugins: None,
    }
}

fn write_settings(
    environment: &BTreeMap<String, String>,
    settings: &ghostty::Settings,
) -> Result<Value, String> {
    let path = location(environment).ok_or("Could not find Zeno's configuration directory.")?;
    let home = crate::environment::zeno_home(environment).map(PathBuf::from);
    let mut file = ConfigFile::open(&path, home.as_deref())?;
    let doc = file.document_mut();
    let around = surroundings(environment, home.as_deref());
    let existing_refusals = read_settings(&path, doc, &around)
        .map(|config| config.refused_sections)
        .unwrap_or_default();
    set_values(doc, settings)?;
    if !settings.palette.is_empty() {
        let baseline = read_settings(&path, doc, &around)?.appearance.colors.palette;
        set_palette(doc, &settings.palette, baseline)?;
    }
    set_shortcuts(doc, &settings.keymap, settings.resize_step_points)?;
    check_refusals(
        &read_settings(&path, doc, &around)?,
        &existing_refusals,
        !settings.keymap.is_empty(),
    )?;
    file.save()?;
    Ok(json!({"saved": true}))
}

fn check_preview(
    environment: &BTreeMap<String, String>,
    settings: &mut ghostty::Settings,
) -> Result<(usize, bool), String> {
    if settings.keymap.is_empty() && (settings.palette.is_empty() || settings.palette.len() == 16) {
        return Ok((0, false));
    }
    let path = location(environment).ok_or("Could not find Zeno's configuration directory.")?;
    let home = crate::environment::zeno_home(environment).map(PathBuf::from);
    let around = surroundings(environment, home.as_deref());
    let mut file = ConfigFile::open(&path, home.as_deref())?;
    let doc = file.document_mut();
    set_values(doc, settings)?;
    let current = read_settings(&path, doc, &around)?;
    let skipped_palette = !settings.palette.is_empty()
        && settings.palette.len() < 16
        && current.appearance.colors.palette.is_none();
    if skipped_palette {
        settings.palette.clear();
    }

    let count_before = settings.keymap.len();
    if let Some(points) = settings.resize_step_points
        && current.feel.resize_step.is_some_and(|step| step != config::ResizeStep::Points(points))
    {
        settings.keymap.retain(|action, _| !is_resize(action));
        settings.resize_step_points = None;
    }

    let check = |candidate: &DocumentMut| {
        check_refusals(&read_settings(&path, candidate, &around)?, &current.refused_sections, true)
    };
    let mut candidate = doc.clone();
    set_shortcuts(&mut candidate, &settings.keymap, settings.resize_step_points)?;
    if !settings.keymap.is_empty() && check(&candidate).is_err() {
        settings.keymap.retain(|action, chord| {
            let mut candidate = doc.clone();
            let resize_step_points = settings.resize_step_points.filter(|_| is_resize(action));
            let binding = BTreeMap::from([(action.clone(), chord.clone())]);
            if set_shortcuts(&mut candidate, &binding, resize_step_points)
                .and_then(|()| check(&candidate))
                .is_err()
            {
                return false;
            }
            *doc = candidate;
            true
        });
        settings.resize_step_points = settings
            .resize_step_points
            .filter(|_| settings.keymap.keys().any(|name| is_resize(name)));
    }
    Ok((count_before - settings.keymap.len(), skipped_palette))
}

fn is_resize(action: &str) -> bool {
    action.starts_with("core.resize_")
}

fn read_settings(
    path: &Path,
    doc: &DocumentMut,
    around: &Surroundings<'_>,
) -> Result<config::Config, String> {
    config::read_with_text(path, &doc.to_string(), around).map_err(|error| match error {
        config::ReadError::Refused(reason) => reason,
        config::ReadError::Root(error) => error.to_string(),
    })
}

fn check_refusals(
    config: &config::Config,
    existing: &[config::RefusedSection],
    imports_shortcuts: bool,
) -> Result<(), String> {
    if let Some(refusal) = config.refused_sections.iter().find(|refusal| {
        (imports_shortcuts && refusal.section == "keymap") || !existing.contains(refusal)
    }) {
        return Err(format!("[{}]: {}", refusal.section, refusal.detail));
    }
    Ok(())
}

fn set_values(doc: &mut DocumentMut, settings: &ghostty::Settings) -> Result<(), String> {
    if let Some(theme) = &settings.theme {
        if !BUILT_IN_THEMES.contains(&theme.as_str()) {
            return Err(format!("No built-in theme named {theme}."));
        }
        set(doc.as_table_mut(), "theme", value(theme.as_str()));
    }
    if let Some(option) = &settings.option_as_alt {
        set(doc.as_table_mut(), "option_as_alt", value(option.as_str()));
    }
    if let Some(bytes) = settings.scrollback_bytes {
        set(doc.as_table_mut(), "scrollback_bytes", value(bytes));
    }
    if let Some(points) = settings.pane_padding_points {
        set(doc.as_table_mut(), "pane_padding", value(i64::from(points)));
    }
    if let Some(hide) = settings.hide_pointer_while_typing {
        set(doc.as_table_mut(), "hide_pointer_while_typing", value(hide));
    }
    if let Some(multiplier) = settings.scroll_multiplier {
        set(doc.as_table_mut(), "scroll_multiplier", value(multiplier));
    }
    if let Some(policy) = &settings.clipboard_write {
        set(doc.as_table_mut(), "clipboard_write", value(policy.as_str()));
    }
    if !settings.shell.is_empty() {
        let shell = table(doc, "shell")?;
        for (feature, enabled) in &settings.shell {
            set(shell, feature, value(*enabled));
        }
    }
    if settings.font_family.is_some() || settings.font_size_points.is_some() {
        let font = table(doc, "font")?;
        if let Some(family) = &settings.font_family {
            set(font, "family", value(family.as_str()));
        }
        if let Some(size) = settings.font_size_points {
            set(font, "size", value(size));
        }
    }
    if settings.cursor_style.is_some() || settings.cursor_blink.is_some() {
        let cursor = table(doc, "cursor")?;
        if let Some(style) = &settings.cursor_style {
            set(cursor, "style", value(style.as_str()));
        }
        if let Some(blink) = settings.cursor_blink {
            set(cursor, "blink", value(blink));
        }
    }
    if !settings.colors.is_empty() {
        let colors = table(doc, "colors")?;
        for (key, rgb) in &settings.colors {
            set(colors, key, value(rgb.as_str()));
        }
    }
    Ok(())
}

fn set_palette(
    doc: &mut DocumentMut,
    overrides: &BTreeMap<u8, String>,
    baseline: Option<[config::Rgb; 16]>,
) -> Result<(), String> {
    if overrides.keys().any(|index| *index >= 16) {
        return Err("Zeno supports palette indices 0 through 15.".into());
    }
    let colors = table(doc, "colors")?;
    if let Some(palette) = colors.get_mut("palette").and_then(Item::as_array_mut) {
        for (index, rgb) in overrides {
            palette.replace(usize::from(*index), rgb.as_str());
        }
    } else {
        let mut palette = Array::new();
        for index in 0_u8..16 {
            let rgb = overrides
                .get(&index)
                .cloned()
                .or_else(|| baseline.map(|palette| palette[usize::from(index)].to_string()))
                .ok_or("Zeno needs all 16 palette colors when its current theme has no palette.")?;
            palette.push(rgb);
        }
        set(colors, "palette", value(palette));
    }
    Ok(())
}

fn set_shortcuts(
    doc: &mut DocumentMut,
    bindings: &BTreeMap<String, String>,
    resize_step_points: Option<u16>,
) -> Result<(), String> {
    if let Some(points) = resize_step_points {
        set(doc.as_table_mut(), "resize_step", value(format!("{points}px")));
    }
    if !bindings.is_empty() {
        let keymap = table(doc, "keymap")?;
        for (name, chord) in bindings {
            let action = zeno_core::input::Action::parse_catalog(name)
                .ok_or_else(|| format!("No Zeno action named {name}."))?;
            if let Some(core) = keymap.get_mut("core").and_then(Item::as_table_like_mut)
                && core.contains_key(action.as_str())
            {
                set(core, action.as_str(), value(chord.as_str()));
            } else {
                set(keymap, name, value(chord.as_str()));
            }
        }
    }
    Ok(())
}

fn table<'a>(doc: &'a mut DocumentMut, name: &str) -> Result<&'a mut dyn TableLike, String> {
    doc.entry(name)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| format!("Zeno's {name} setting must be a table."))
}

fn set(table: &mut dyn TableLike, key: &str, replacement: Item) {
    let Item::Value(mut replacement) = replacement else { unreachable!("settings are values") };
    if let Some(previous) = table.get_mut(key).and_then(Item::as_value_mut) {
        *replacement.decor_mut() = previous.decor().clone();
        *previous = replacement;
    } else {
        table.insert(key, Item::Value(replacement));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("zeno-setup-{}-{name}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn theme_and_import_create_the_config_and_edit_only_the_selected_values() {
        let scratch = Scratch::new("config");
        let root = scratch.0.join("zeno");
        let environment = BTreeMap::from([
            ("HOME".into(), scratch.0.display().to_string()),
            ("ZENO_HOME".into(), root.display().to_string()),
        ]);
        let path = root.join("config.toml");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("defaults.toml"), "[font]\nfamily = 'Menlo'").unwrap();
        assert_eq!(themes(&environment)["selected"], "tokyo-night");
        write_settings(
            &environment,
            &ghostty::Settings { theme: Some("rose-pine".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theme = \"rose-pine\"\n");
        let target = scratch.0.join("symlink-target.toml");
        let config = "# keep this\ninclude = [\"defaults.toml\"]\ntheme  =  \"rose-pine\" # keep this too\n\n[font]\nsize = 17\n";
        std::fs::write(&target, config).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        write_settings(
            &environment,
            &ghostty::Settings {
                theme: Some("gruvbox-dark".into()),
                font_size_points: Some(14.0),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(path.is_symlink());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            config.replace("\"rose-pine\"", "\"gruvbox-dark\"").replace("= 17", "= 14.0")
        );
        assert_eq!(themes(&environment)["selected"], "gruvbox-dark");
        std::fs::write(&target, "theme = [").unwrap();
        assert!(
            write_settings(
                &environment,
                &ghostty::Settings { theme: Some("tokyo-night".into()), ..Default::default() }
            )
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "theme = [");
    }

    fn ghostty_config(name: &str, text: &str) -> (Scratch, BTreeMap<String, String>, PathBuf) {
        let scratch = Scratch::new(name);
        let root = scratch.0.join("zeno");
        let xdg = scratch.0.join("xdg");
        std::fs::create_dir_all(xdg.join("ghostty")).unwrap();
        std::fs::write(xdg.join("ghostty/config.ghostty"), text).unwrap();
        std::fs::create_dir(&root).unwrap();
        let environment = BTreeMap::from([
            ("HOME".into(), scratch.0.display().to_string()),
            ("XDG_CONFIG_HOME".into(), xdg.display().to_string()),
            ("ZENO_HOME".into(), root.display().to_string()),
        ]);
        (scratch, environment, root.join("config.toml"))
    }

    const GHOSTTY_SETTINGS: &str = "
font-family = SF Mono
font-size = 14.5
theme = Rosé Pine
cursor-style = block_hollow
cursor-style-blink = false
window-padding-x = 4
window-padding-y = 4,4
mouse-hide-while-typing = true
mouse-scroll-multiplier = 1.5
clipboard-write = deny
macos-option-as-alt = left
scrollback-limit = 20000000
shell-integration-features = no-ssh-env,ssh-terminfo,sudo
background = #222333
foreground = #ddebff
cursor-color = #010203
selection-background = #406080
selection-foreground = #fefefe
palette = 0=#334455
palette = 9=#556677
palette = 20=#fff000
keybind = super+shift+d=new_split:right
keybind = cmd+t=new_tab
keybind = ctrl+t=reload_config
keybind = cmd+left=goto_split:left
keybind = ctrl+x=resize_split:right,150
";

    #[test]
    fn previewed_settings_round_trip_into_zeno_config() {
        let (_scratch, environment, path) = ghostty_config("round-trip", GHOSTTY_SETTINGS);
        let before = r##"# my config
include = ["shortcuts.toml"]
font = { size = 13 }
[colors]
focus_ring = "#abcdef"
background   = "#000000" # keep this
[text]
"ctrl+t" = "existing"
[keymap]
core.split_right   = "cmd+d" # keep this too
"##;
        std::fs::write(&path, before).unwrap();
        std::fs::write(
            path.with_file_name("shortcuts.toml"),
            "[keymap]\n\"core.new_window\" = \"cmd+t\"\n",
        )
        .unwrap();
        let preview = ghostty::preview(&environment).unwrap();
        assert_eq!(preview["rows"].as_array().unwrap().len(), 5);
        assert_eq!(preview["rows"][1]["detail"], "rose-pine, 5 custom colors, 2 palette entries");
        assert_eq!(preview["rows"][4]["detail"], "2 ready to import");
        assert_eq!(preview["skipped"], json!(["palette entries", "3 keyboard shortcuts"]));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let mut out = Vec::new();
        let mut errors = Vec::new();
        assert_eq!(
            run(
                &["import".into(), preview["settings"].to_string()],
                &environment,
                &mut out,
                &mut errors,
            ),
            0,
            "{}",
            String::from_utf8_lossy(&errors)
        );
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("# my config\ninclude = [\"shortcuts.toml\"]\n"));
        assert!(after.contains("background   = \"#222333\" # keep this"));
        assert!(after.contains("core.split_right   = \"super+shift+d\" # keep this too"));
        let config =
            config::read_with_text(&path, &after, &surroundings(&environment, None)).unwrap();
        assert!(config.refused_sections.is_empty());
        assert_eq!(config.theme.as_deref(), Some("rose-pine"));
        assert_eq!(config.appearance.font.family.as_deref(), Some("SF Mono"));
        assert_eq!(config.appearance.font.size, Some(14.5));
        assert_eq!(config.appearance.cursor.style, Some(config::CursorStyle::Hollow));
        assert_eq!(config.appearance.cursor.blink, Some(false));
        assert_eq!(config.appearance.pane_padding, Some(4));
        assert!(config.feel.hide_pointer_while_typing);
        assert!((config.feel.scroll_multiplier - 1.5).abs() < f64::EPSILON);
        assert_eq!(config.feel.resize_step, Some(config::ResizeStep::Points(150)));
        assert_eq!(config.panes.clipboard_write, config::ClipboardWrite::Deny);
        assert_eq!(config.panes.scrollback_bytes, Some(20_000_000));
        assert_eq!(config.panes.shell.ssh_env, Some(false));
        assert_eq!(config.panes.shell.ssh_terminfo, Some(true));
        assert_eq!(config.panes.shell.sudo, Some(true));
        let colors = config.appearance.colors;
        assert_eq!(colors.focus_ring, Some(config::Rgb::parse("#abcdef").unwrap()));
        assert_eq!(colors.selection_foreground, Some(config::Rgb::parse("#fefefe").unwrap()));
        let palette = colors.palette.unwrap();
        assert_eq!(palette[0].to_string(), "#334455");
        assert_eq!(palette[9].to_string(), "#556677");
        let rose_pine =
            config::read_with_text(&path, "theme = \"rose-pine\"", &Surroundings::default())
                .unwrap()
                .appearance
                .colors
                .palette
                .unwrap();
        assert_eq!(palette[1], rose_pine[1]);
        assert_eq!(
            config.bindings.chord(zeno_core::input::Action::SplitRight),
            Some(zeno_core::input::Chord::parse("cmd+shift+d").unwrap())
        );
    }

    #[test]
    fn invalid_import_does_not_write_a_refused_keymap() {
        let (_scratch, environment, path) = ghostty_config("refused", "");
        let before = "# keep\n[text]\n\"ctrl+a\" = \"a\"\n";
        std::fs::write(&path, before).unwrap();
        let settings = ghostty::Settings {
            clipboard_write: Some("deny".into()),
            keymap: BTreeMap::from([("core.new_tab".into(), "ctrl+a".into())]),
            ..Default::default()
        };
        let error = write_settings(&environment, &settings).unwrap_err();
        assert!(error.contains("[keymap]"), "{error}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), before);
    }

    #[test]
    fn an_already_refused_keymap_does_not_block_other_settings() {
        let (_scratch, environment, path) = ghostty_config(
            "refused-before-preview",
            "font-size = 18\nkeybind = cmd+d=new_split:right\npalette = 1=#aabbcc\n",
        );
        let before = "[keymap]\n\"bad key\" = \"cmd+t\"\n";
        std::fs::write(&path, before).unwrap();
        let preview = ghostty::preview(&environment).unwrap();
        assert_eq!(preview["skipped"], json!(["1 keyboard shortcut"]));
        let settings = serde_json::from_value(preview["settings"].clone()).unwrap();
        write_settings(&environment, &settings).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains(before));
        let config = config::read_with_text(&path, &after, &Surroundings::default()).unwrap();
        assert_eq!(config.appearance.font.size, Some(18.0));
        assert_eq!(config.appearance.colors.palette.unwrap()[1].to_string(), "#aabbcc");
        assert_eq!(config.refused_sections.len(), 1);
    }

    #[test]
    fn palette_overrides_keep_existing_array_comments() {
        let (_scratch, environment, path) = ghostty_config("palette", "palette = 1=#aabbcc");
        let original = format!(
            "[colors]\npalette = [\n  \"#112233\",\n  \"#222222\", # second entry\n{}]\n",
            "  \"#123456\",\n".repeat(14)
        );
        std::fs::write(&path, &original).unwrap();
        let preview = ghostty::preview(&environment).unwrap();
        let settings = serde_json::from_value(preview["settings"].clone()).unwrap();
        write_settings(&environment, &settings).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), original.replace("#222222", "#aabbcc"));
    }
}
