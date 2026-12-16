use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use toml_edit::{Item, Table, TableLike, value};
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
        [verb] if verb == "themes" => themes(environment),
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

fn themes(environment: &BTreeMap<String, String>) -> Result<Value, String> {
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
    Ok(json!({ "selected": selected, "previews": previews }))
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
    if settings.font_family.is_some() || settings.font_size_points.is_some() {
        let font = doc.entry("font").or_insert_with(|| Item::Table(Table::new()));
        let font = font.as_table_like_mut().ok_or("Zeno's font setting must be a table.")?;
        if let Some(family) = &settings.font_family {
            set(font, "family", value(family.as_str()));
        }
        if let Some(size) = settings.font_size_points {
            set(font, "size", value(size));
        }
    }
    match config::read_with_text(
        &path,
        &doc.to_string(),
        &surroundings(environment, home.as_deref()),
    ) {
        Ok(_) => {}
        Err(config::ReadError::Refused(reason)) => return Err(reason),
        Err(config::ReadError::Root(error)) => return Err(error.to_string()),
    }
    file.save()?;
    Ok(json!({"saved": true}))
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
        assert_eq!(themes(&environment).unwrap()["selected"], "tokyo-night");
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
        assert_eq!(themes(&environment).unwrap()["selected"], "gruvbox-dark");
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
}
