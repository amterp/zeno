use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeno_core::config::BUILT_IN_THEMES;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Settings {
    pub font_family: Option<String>,
    pub font_size_points: Option<f64>,
    pub option_as_alt: Option<String>,
    pub scrollback_bytes: Option<i64>,
    pub theme: Option<String>,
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
    Ok(json!({
        "sources": import.sources,
        "settings": import.settings,
        "skipped": import.skipped,
    }))
}

#[derive(Default)]
struct Import {
    sources: Vec<PathBuf>,
    included: BTreeSet<PathBuf>,
    includes: VecDeque<(PathBuf, bool)>,
    settings: Settings,
    skipped: BTreeSet<&'static str>,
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
        let given = (!value.is_empty()).then_some(value);
        let (label, invalid) = match key {
            "font-family" => {
                if given.is_none() {
                    self.settings.font_family = None;
                } else if self.settings.font_family.is_none() {
                    self.settings.font_family = given.map(str::to_owned);
                }
                return;
            }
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
            "scrollback-limit-lines" => ("Output history in lines", true),
            "keybind" => ("Keyboard shortcuts", true),
            _ => return,
        };
        if invalid && given.is_some() {
            self.skipped.insert(label);
        } else {
            self.skipped.remove(label);
        }
    }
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
            }
        );
        assert_eq!(import.skipped, BTreeSet::from(["Keyboard shortcuts"]));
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
}
