use toml::Table;

use crate::callsigns::CallsignSettings;

use super::{block, strings};

const KEYS: [&str; 2] = ["add", "exclude"];

/// `[callsigns]`: words to draw beside the built-in ones, and built-in words never to draw.
pub(super) fn read(root: &Table) -> Result<CallsignSettings, String> {
    let Some(block) = block(root, "callsigns", &KEYS)? else {
        return Ok(CallsignSettings::default());
    };
    let place = "[callsigns] in the config file";
    let add = strings(&block, "add", place)?.unwrap_or_default();
    let exclude = strings(&block, "exclude", place)?.unwrap_or_default();
    CallsignSettings::new(add, exclude)
        .map_err(|why| format!("{place}: {why}. None of the file was applied."))
}
