use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{COLOR_KEYS, Colors, Rgb, block, block_in, color, known_keys, read_colors, string};

const SURFACES: [&str; 3] = ["sidebar", "header", "surface"];
const SURFACE_KEYS: [&str; 5] = ["background", "raised", "text", "dim_text", "accent"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChromeColors {
    pub sidebar: ChromeSurface,
    pub header: ChromeSurface,
    pub surface: ChromeSurface,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChromeSurface {
    pub background: Option<Rgb>,
    pub raised: Option<Rgb>,
    pub text: Option<Rgb>,
    pub dim_text: Option<Rgb>,
    pub accent: Option<Rgb>,
}

impl ChromeColors {
    fn over(self, base: Self) -> Self {
        Self {
            sidebar: self.sidebar.over(base.sidebar),
            header: self.header.over(base.header),
            surface: self.surface.over(base.surface),
        }
    }
}

impl ChromeSurface {
    fn over(self, base: Self) -> Self {
        Self {
            background: self.background.or(base.background),
            raised: self.raised.or(base.raised),
            text: self.text.or(base.text),
            dim_text: self.dim_text.or(base.dim_text),
            accent: self.accent.or(base.accent),
        }
    }
}

#[derive(Debug)]
pub struct ThemeFile {
    source: String,
    text: String,
    themed_sidebar: bool,
}

impl ThemeFile {
    pub fn new(source: String, text: String) -> Self {
        Self { source, text, themed_sidebar: true }
    }

    /// Why the theme would be refused, if it would: what a reload says of it, asked before the
    /// file is put where a reload reads it.
    pub fn check(&self) -> Result<(), String> {
        self.read().map(|_| ())
    }

    /// The theme's colors, its chrome, and whether its `[meta]` says it is dark.
    fn read(&self) -> Result<(toml::Table, ChromeColors, Option<bool>), String> {
        let source = format!("theme {:?}", self.source);
        let root: toml::Table = toml::from_str(&self.text).map_err(|error| {
            format!("{source} is not valid TOML. None of the config was applied. {error}")
        })?;
        known_keys(root.keys(), &["meta", "colors", "chrome"], &source)?;
        let mut dark = None;
        if let Some(meta) = block_in(&root, "meta", &["name", "author", "appearance"], &source)? {
            let scope = format!("{source}'s [meta]");
            for key in ["name", "author"] {
                string(&meta, key, &scope)?;
            }
            dark = match string(&meta, "appearance", &scope)?.as_deref() {
                None => None,
                Some("dark") => Some(true),
                Some("light") => Some(false),
                Some(other) => {
                    return Err(format!(
                        "`appearance` in {scope} must be \"dark\" or \"light\", got {other:?}. \
                         None of the config was applied."
                    ));
                }
            };
        }
        let colors = block_in(&root, "colors", &COLOR_KEYS, &source)?.unwrap_or_default();
        read_colors(&colors, &format!("{source}'s [colors]"))?;
        let chrome = read_chrome(&root, &source)?;
        Ok((colors, chrome, dark))
    }
}

/// The themes Muster ships, by name.
pub const BUILT_IN_THEMES: [&str; 6] = [
    DEFAULT_THEME,
    "tokyo-night",
    "catppuccin-mocha",
    "gruvbox-dark",
    "catppuccin-latte",
    LEGACY_THEME,
];

/// The built-in theme a config that names none gets.
pub(super) const DEFAULT_THEME: &str = "onedark-pro";

/// The renderer's own colors with a platform-colored agent list.
const LEGACY_THEME: &str = "muster-legacy";

/// Where a theme found by name came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeSource {
    BuiltIn,
    /// An installed package's `themes/`, by the package's label: `widgets@0123456789ab`.
    Package(String),
    /// `~/.muster/themes/`.
    Local,
}

/// One theme a name could reach, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeOffer {
    pub source: ThemeSource,
    /// The file, for every source but a built-in one.
    pub path: Option<PathBuf>,
}

/// Every name a theme can be chosen by, each with what it reaches, lowest layer first:
/// built in, then each installed package's, then `~/.muster/themes/`. The last offer is the one
/// in use, except where two packages offer a name and nothing above them does, which
/// [`find_theme`] refuses.
pub fn theme_offers(
    muster_home: Option<&Path>,
) -> Result<BTreeMap<String, Vec<ThemeOffer>>, String> {
    let mut offers: BTreeMap<String, Vec<ThemeOffer>> = BTreeMap::new();
    for name in BUILT_IN_THEMES {
        offers
            .entry(name.to_string())
            .or_default()
            .push(ThemeOffer { source: ThemeSource::BuiltIn, path: None });
    }
    let Some(home) = muster_home else { return Ok(offers) };
    for package in crate::packages::installed(&crate::packages::root(home)) {
        for (name, path) in theme_files(&package.kind(crate::packages::THEMES))? {
            let source = ThemeSource::Package(package.record.label());
            offers.entry(name).or_default().push(ThemeOffer { source, path: Some(path) });
        }
    }
    for (name, path) in theme_files(&home.join("themes"))? {
        offers
            .entry(name)
            .or_default()
            .push(ThemeOffer { source: ThemeSource::Local, path: Some(path) });
    }
    Ok(offers)
}

/// The theme `name` reaches, or none when no layer offers it.
pub fn find_theme(name: &str, muster_home: Option<&Path>) -> Result<Option<ThemeFile>, String> {
    find_theme_with(name, muster_home, |path| {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("Could not read theme file {}: {error}.", path.display()))?;
        Ok(ThemeFile::new(path.display().to_string(), text))
    })
}

pub(super) fn find_theme_with(
    name: &str,
    muster_home: Option<&Path>,
    read: impl FnOnce(&Path) -> Result<ThemeFile, String>,
) -> Result<Option<ThemeFile>, String> {
    let offers = theme_offers(muster_home)?;
    let Some(in_use) = offers.get(name).and_then(|offered| offered.last()) else { return Ok(None) };
    let offered = &offers[name];
    let packages: Vec<&ThemeOffer> =
        offered.iter().filter(|offer| matches!(offer.source, ThemeSource::Package(_))).collect();
    if in_use.source != ThemeSource::Local && packages.len() > 1 {
        let paths: Vec<String> = packages
            .iter()
            .filter_map(|offer| offer.path.as_ref())
            .map(|path| path.display().to_string())
            .collect();
        return Err(format!(
            "More than one package provides {:?}: {}. Set `theme` to the file path.",
            format!("{name}.toml"),
            paths.join(", ")
        ));
    }
    match &in_use.path {
        None => Ok(built_in_theme(name)),
        Some(path) => read(path).map(Some),
    }
}

/// The `<name>.toml` files in `directory`, by name, or none when it is not there.
fn theme_files(directory: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let describe = |error| format!("Could not list themes in {}: {error}.", directory.display());
    let found = match std::fs::read_dir(directory) {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(describe(error)),
    };
    let mut files = Vec::new();
    for entry in found {
        let path = entry.map_err(describe)?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".toml"));
        if let Some(name) = name.filter(|name| !name.starts_with('.'))
            && path.is_file()
        {
            files.push((name.to_string(), path.clone()));
        }
    }
    files.sort();
    Ok(files)
}

pub fn built_in_theme(name: &str) -> Option<ThemeFile> {
    let text = match name {
        DEFAULT_THEME => include_str!("themes/onedark-pro.toml"),
        LEGACY_THEME => include_str!("themes/muster-legacy.toml"),
        "tokyo-night" => include_str!("themes/tokyo-night.toml"),
        "catppuccin-mocha" => include_str!("themes/catppuccin-mocha.toml"),
        "gruvbox-dark" => include_str!("themes/gruvbox-dark.toml"),
        "catppuccin-latte" => include_str!("themes/catppuccin-latte.toml"),
        _ => return None,
    };
    Some(ThemeFile { source: name.into(), text: text.into(), themed_sidebar: name != LEGACY_THEME })
}

/// What the theme and the config file's own color keys add up to.
pub(super) struct Combined {
    pub colors: Colors,
    pub chrome: ChromeColors,
    pub themed_sidebar: bool,
    pub dark: Option<bool>,
}

pub(super) fn appearance(
    root: &toml::Table,
    load: impl FnOnce(&str) -> Result<ThemeFile, String>,
) -> Result<Combined, String> {
    let colors = block(root, "colors", &COLOR_KEYS)?.unwrap_or_default();
    let chrome = read_chrome(root, "the config file")?;
    let file = match string(root, "theme", "the config file")? {
        // Never through `load`, where an installed package could replace the default or make
        // its name ambiguous for somebody who chose no theme.
        None => built_in_theme(DEFAULT_THEME).expect("the default theme is built in"),
        Some(name) if name.trim().is_empty() => {
            return Err(
                "`theme` must name a theme or a TOML file. None of the config was applied.".into(),
            );
        }
        Some(name) => {
            load(&name).map_err(|error| format!("{error} None of the config was applied."))?
        }
    };
    let (mut base_colors, base_chrome, declared_dark) = file.read()?;
    // A theme's word on dark or light is about its own backgrounds, so it stops counting once
    // the config file paints the background the window's title bar takes its color from.
    let repainted = colors.contains_key("background") || chrome.sidebar.background.is_some();
    base_colors.extend(colors);
    Ok(Combined {
        colors: read_colors(&base_colors, "the config file's [colors]")?,
        chrome: chrome.over(base_chrome),
        themed_sidebar: file.themed_sidebar,
        dark: declared_dark.filter(|_| !repainted),
    })
}

fn read_chrome(root: &toml::Table, source: &str) -> Result<ChromeColors, String> {
    let Some(chrome) = block_in(root, "chrome", &SURFACES, source)? else {
        return Ok(ChromeColors::default());
    };
    let surface = |name| -> Result<ChromeSurface, String> {
        let Some(value) = chrome.get(name) else { return Ok(ChromeSurface::default()) };
        let scope = format!("{source}'s [chrome.{name}]");
        let table = value
            .as_table()
            .ok_or_else(|| format!("{scope} must be a table. None of the config was applied."))?;
        known_keys(table.keys(), &SURFACE_KEYS, &scope)?;
        Ok(ChromeSurface {
            background: color(table, "background", &scope)?,
            raised: color(table, "raised", &scope)?,
            text: color(table, "text", &scope)?,
            dim_text: color(table, "dim_text", &scope)?,
            accent: color(table, "accent", &scope)?,
        })
    };
    Ok(ChromeColors {
        sidebar: surface("sidebar")?,
        header: surface("header")?,
        surface: surface("surface")?,
    })
}
