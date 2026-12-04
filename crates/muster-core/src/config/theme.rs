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

    fn read(&self) -> Result<(toml::Table, ChromeColors), String> {
        let source = format!("theme {:?}", self.source);
        let root: toml::Table = toml::from_str(&self.text).map_err(|error| {
            format!("{source} is not valid TOML. None of the config was applied. {error}")
        })?;
        known_keys(root.keys(), &["meta", "colors", "chrome"], &source)?;
        if let Some(meta) = block_in(&root, "meta", &["name", "author", "appearance"], &source)? {
            let scope = format!("{source}'s [meta]");
            for key in ["name", "author"] {
                string(&meta, key, &scope)?;
            }
            if let Some(appearance) = string(&meta, "appearance", &scope)?
                && !matches!(appearance.as_str(), "dark" | "light")
            {
                return Err(format!(
                    "`appearance` in {scope} must be \"dark\" or \"light\", got {appearance:?}. \
                     None of the config was applied."
                ));
            }
        }
        let colors = block_in(&root, "colors", &COLOR_KEYS, &source)?.unwrap_or_default();
        read_colors(&colors, &format!("{source}'s [colors]"))?;
        let chrome = read_chrome(&root, &source)?;
        Ok((colors, chrome))
    }
}

pub fn built_in_theme(name: &str) -> Option<ThemeFile> {
    let text = match name {
        "muster-default" => include_str!("themes/muster-default.toml"),
        "tokyo-night" => include_str!("themes/tokyo-night.toml"),
        "catppuccin-mocha" => include_str!("themes/catppuccin-mocha.toml"),
        "gruvbox-dark" => include_str!("themes/gruvbox-dark.toml"),
        "catppuccin-latte" => include_str!("themes/catppuccin-latte.toml"),
        _ => return None,
    };
    Some(ThemeFile {
        source: name.into(),
        text: text.into(),
        themed_sidebar: name != "muster-default",
    })
}

pub(super) fn appearance(
    root: &toml::Table,
    load: impl FnOnce(&str) -> Result<ThemeFile, String>,
) -> Result<(Colors, ChromeColors, bool), String> {
    let colors = block(root, "colors", &COLOR_KEYS)?.unwrap_or_default();
    let chrome = read_chrome(root, "the config file")?;
    let Some(name) = string(root, "theme", "the config file")? else {
        return Ok((read_colors(&colors, "the config file's [colors]")?, chrome, false));
    };
    if name.trim().is_empty() {
        return Err(
            "`theme` must name a theme or a TOML file. None of the config was applied.".into()
        );
    }
    let file = load(&name).map_err(|error| format!("{error} None of the config was applied."))?;
    let (mut base_colors, base_chrome) = file.read()?;
    base_colors.extend(colors);
    Ok((
        read_colors(&base_colors, "the config file's [colors]")?,
        chrome.over(base_chrome),
        file.themed_sidebar,
    ))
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
