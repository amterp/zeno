use toml::Table;

use crate::link_rules::{ConfigLinkRule, LinkRule, check_count};

use super::{known_keys, string};

pub(super) fn read(root: &Table) -> Result<Vec<ConfigLinkRule>, String> {
    let Some(value) = root.get("links") else { return Ok(Vec::new()) };
    let entries = value.as_array().ok_or("Write each custom link as a `[[links]]` block.")?;
    check_count(entries.len())?;
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let place = format!("[[links]] rule {}", index + 1);
            let table = entry.as_table().ok_or_else(|| format!("{place} must be a table"))?;
            known_keys(table.keys(), &["pattern", "url", "preview"], &place)?;
            let required =
                |key| string(table, key, &place)?.ok_or_else(|| format!("{place} needs `{key}`"));
            let rule = LinkRule::new(
                required("pattern")?,
                Some(required("url")?),
                None,
                string(table, "preview", &place)?,
            )
            .map_err(|why| format!("{place} is invalid ({why})"))?;
            Ok(ConfigLinkRule { file: None, index, rule })
        })
        .collect()
}
