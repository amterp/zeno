//! What Zeno tells each daemon about itself, from the config file.
//!
//! A daemon reads no config of Zeno's (MIP-3, section 9; Fencil: daemon-protocol-and-versioning),
//! so everything it needs arrives over
//! the protocol: at connect, and again whenever the config changes. The shell a pane runs and
//! how much history it keeps are the daemon's to act on; the palette and the cursor are what
//! the daemon tells programs that ask, so they must be what the window draws.
//!
//! Pure, so the one rule here that is a decision rather than a copy - what palette a config
//! that named only some colours stands for - is answerable to a test.

use crate::config::{ClipboardWrite, Config, ConfigSchedule, Cursor, OpenUrls, Rgb, Shell};
use crate::plugin_code::PluginCode;
use crate::telemetry::TelemetrySettings;

/// Ghostty's own default background and foreground (`src/config/Config.zig`), which the
/// renderer draws when the config names none.
const DEFAULT_BACKGROUND: Rgb = Rgb { red: 0x28, green: 0x2c, blue: 0x34 };
const DEFAULT_FOREGROUND: Rgb = Rgb { red: 0xff, green: 0xff, blue: 0xff };

/// History a pane keeps when the config file does not say, in bytes. The same number as
/// Ghostty's `scrollback-limit-bytes` default. A daemon uses it for its copy of a pane's
/// history, and the surface that draws the pane is told the limit in force, so the two hold
/// the same amount whatever libghostty's own default is.
pub const DEFAULT_SCROLLBACK_BYTES: u64 = 50_000_000;

/// Everything one daemon is told, as of one config.
#[derive(Debug, Clone, PartialEq)]
pub struct DaemonSettings {
    pub shell: Shell,
    pub scrollback_bytes: Option<u64>,
    /// `None` when the config names no colour at all, so the daemon keeps libghostty's own
    /// palette, which is what the renderer draws then too.
    pub palette: Option<Palette>,
    pub cursor: Cursor,
    /// Whether programs may set the clipboard. The window applies a write; the daemon is told
    /// so that a program asking what the terminal supports gets the truth.
    pub clipboard_write: ClipboardWrite,
    pub open_urls: OpenUrls,
    /// How far a wheel turn scrolls a program, which the daemon applies after rounding a notch
    /// up to one, as the surface applies it to its own scrolling.
    pub scroll_multiplier: f64,
    /// Whether the daemon types a pane's name into its agent's session as its name.
    pub name_sessions: bool,
    /// Whether a pane whose agent reported its session comes back running that session after a
    /// restart, rather than as a shell.
    pub resume_agents: bool,
    /// How long a pane closed from now on can be reopened, in minutes; 0 for not at all.
    pub reopen_closed_minutes: u32,
    /// Whether the daemon saves each pane's scrollback to disk, for a restart or a reopen to
    /// bring back.
    pub persist_scrollback: bool,
    /// Whether the daemon records how Zeno is used, and how much of it it keeps.
    pub telemetry: TelemetrySettings,
    /// What messages call the human, as the file names it; none for the login name, which
    /// only the side that sends this can look up.
    pub human_name: Option<String>,
    /// Which words the daemon draws a new pane's callsign from.
    pub callsigns: crate::callsigns::CallsignSettings,
    /// Every Lua plugin's settings, as [`crate::config::Panes::plugin_settings`] holds them.
    pub plugin_settings: String,
    /// The plugins beside the config file, which the side that reads the file reads too: a
    /// config alone pushes none.
    pub plugin_code: PluginCode,
    pub link_rules_generation: String,
    pub config_schedules: Option<ConfigSchedules>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSchedules {
    pub source_install: String,
    pub schedules: Vec<ConfigSchedule>,
    pub local_daemon: String,
}

/// The colours programs are told the terminal has, when they ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    /// The sixteen the config named, or none for libghostty's own.
    pub entries: Vec<Rgb>,
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Option<Rgb>,
    /// Whether the background is dark, which is what a program asking for the colour scheme
    /// (mode 2031) is told.
    pub dark: bool,
}

impl Default for DaemonSettings {
    /// What an empty config file says.
    fn default() -> DaemonSettings {
        DaemonSettings::from(&Config::default())
    }
}

impl DaemonSettings {
    pub fn from(config: &Config) -> DaemonSettings {
        let colors = &config.appearance.colors;
        let named = colors.background.is_some()
            || colors.foreground.is_some()
            || colors.cursor.is_some()
            || colors.palette.is_some();
        let palette = named.then(|| {
            // A colour the config left out is the renderer's default, so the daemon answers
            // with what the window actually draws.
            let background = colors.background.unwrap_or(DEFAULT_BACKGROUND);
            Palette {
                entries: colors.palette.map(|entries| entries.to_vec()).unwrap_or_default(),
                foreground: colors.foreground.unwrap_or(DEFAULT_FOREGROUND),
                background,
                cursor: colors.cursor,
                dark: is_dark(background),
            }
        });
        DaemonSettings {
            shell: config.panes.shell.clone(),
            scrollback_bytes: config.panes.scrollback_bytes,
            palette,
            cursor: config.appearance.cursor,
            clipboard_write: config.panes.clipboard_write,
            open_urls: config.open_urls,
            scroll_multiplier: config.feel.scroll_multiplier,
            name_sessions: config.panes.name_sessions,
            resume_agents: config.panes.resume_agents,
            reopen_closed_minutes: config.panes.reopen_closed_minutes,
            persist_scrollback: config.panes.persist_scrollback,
            telemetry: config.telemetry,
            human_name: config.human_name.clone(),
            callsigns: config.callsigns.clone(),
            plugin_settings: config.panes.plugin_settings.clone(),
            plugin_code: PluginCode::default(),
            link_rules_generation: String::new(),
            config_schedules: None,
        }
    }
}

/// Whether a background is dark: its relative luminance below the middle, by the sRGB weights.
fn is_dark(color: Rgb) -> bool {
    let luminance = 0.2126 * f64::from(color.red)
        + 0.7152 * f64::from(color.green)
        + 0.0722 * f64::from(color.blue);
    luminance < 128.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Config {
        crate::config::parse(text).expect("the case's config parses")
    }

    fn with_empty_theme(settings: &str) -> Config {
        crate::config::parse_with_theme(&format!("theme = \"empty\"\n{settings}"), |_| {
            Ok(crate::config::ThemeFile::new("empty.toml".into(), String::new()))
        })
        .unwrap()
    }

    #[test]
    fn a_theme_naming_no_colour_leaves_the_daemon_its_own_palette() {
        assert_eq!(DaemonSettings::from(&with_empty_theme("")).palette, None);
    }

    #[test]
    fn an_empty_config_gives_the_daemon_the_default_themes_palette() {
        let palette = DaemonSettings::from(&config("")).palette.expect("the theme's colors");
        assert_eq!(palette.background.to_string(), "#1a1b26");
        assert_eq!(palette.entries.len(), 16);
        assert!(palette.dark);
    }

    /// A config that names a background and nothing else still tells a program the foreground
    /// the window draws, which is the renderer's default.
    #[test]
    fn a_colour_left_out_is_the_one_the_renderer_draws() {
        let settings =
            DaemonSettings::from(&with_empty_theme("[colors]\nbackground = \"#fafafa\"\n"));
        let palette = settings.palette.expect("a background was named");
        assert_eq!(palette.foreground, DEFAULT_FOREGROUND);
        assert!(palette.entries.is_empty(), "no palette named, so libghostty's stands");
        assert!(!palette.dark, "a near-white background is light");
    }

    #[test]
    fn the_default_background_is_dark() {
        let settings =
            DaemonSettings::from(&with_empty_theme("[colors]\nforeground = \"#dddddd\"\n"));
        assert!(settings.palette.expect("a foreground was named").dark);
    }

    #[test]
    fn the_shell_scrollback_and_cursor_are_the_configs() {
        let settings = DaemonSettings::from(&config(
            "scrollback_bytes = 1000\n[shell]\ncommand = \"/bin/zsh\"\nmode = \"login\"\n\
             [cursor]\nstyle = \"bar\"\nblink = false\n",
        ));
        assert_eq!(settings.scrollback_bytes, Some(1000));
        assert_eq!(settings.shell.command.as_deref(), Some("/bin/zsh"));
        assert_eq!(settings.cursor.blink, Some(false));
    }

    #[test]
    fn scrollback_is_saved_unless_the_config_says_not_to() {
        assert!(DaemonSettings::from(&config("")).persist_scrollback);
        assert!(!DaemonSettings::from(&config("persist_scrollback = false")).persist_scrollback);
    }
}
