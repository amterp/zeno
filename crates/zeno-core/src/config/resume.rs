use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{known_keys, string};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeRule {
    pub command: String,
    pub executable: PathBuf,
    pub directory: PathBuf,
    pub flags: BTreeMap<String, ResumeFlag>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeFlag {
    pub action: ResumeAction,
    pub value: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeAction {
    Keep,
    Drop,
    Refuse,
}

/// Parses a daemon's `resume.toml` file of OSC 7577 resume trust rules.
pub fn parse_resume_rules(text: &str) -> Result<Vec<ResumeRule>, String> {
    let root: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;
    known_keys(root.keys(), &["rules"], "resume.toml")?;
    let Some(rules) = root.get("rules") else { return Ok(Vec::new()) };
    rules
        .as_array()
        .ok_or_else(|| "`rules` in resume.toml must be an array of tables.".to_string())?
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            let location = format!("resume rule {}", index + 1);
            let rule = rule.as_table().ok_or_else(|| format!("{location} must be a table."))?;
            read_rule(rule, &location)
        })
        .collect()
}

fn read_rule(rule: &toml::Table, location: &str) -> Result<ResumeRule, String> {
    known_keys(rule.keys(), &["command", "executable", "directory", "flags"], location)?;
    let command = string(rule, "command", location)?
        .filter(|name| {
            !name.is_empty()
                && !name.chars().any(char::is_control)
                && (Path::new(name).is_absolute()
                    || (!name.contains('/')
                        && !name.starts_with('-')
                        && name != "."
                        && name != ".."))
        })
        .ok_or_else(|| format!("`command` in {location} must be a bare name or absolute path."))?;
    let executable = string(rule, "executable", location)?.unwrap_or_else(|| command.clone());
    let executable = absolute(executable, "executable", location)?;
    let directory =
        absolute(string(rule, "directory", location)?.unwrap_or_default(), "directory", location)?;
    let flags = rule
        .get("flags")
        .map(|flags| {
            flags
                .as_table()
                .ok_or_else(|| format!("`flags` in {location} must be a table."))?
                .iter()
                .map(|(name, value)| Ok((name.clone(), read_flag(name, value, location)?)))
                .collect::<Result<_, String>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(ResumeRule { command, executable, directory, flags })
}

fn absolute(path: String, key: &str, location: &str) -> Result<PathBuf, String> {
    if Path::new(&path).is_absolute() && !path.chars().any(char::is_control) {
        Ok(PathBuf::from(path))
    } else {
        Err(format!("`{key}` in {location} must be an absolute path."))
    }
}

fn read_flag(name: &str, value: &toml::Value, location: &str) -> Result<ResumeFlag, String> {
    let flag = name.as_bytes();
    let valid = match flag {
        [b'-', short] => short.is_ascii_alphanumeric(),
        [b'-', b'-', first, rest @ ..] => {
            first.is_ascii_alphanumeric()
                && rest
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        }
        _ => false,
    };
    if !valid {
        return Err(format!("Flag {name:?} in {location} must be a single short or long option."));
    }
    let flag =
        value.as_table().ok_or_else(|| format!("Flag {name:?} in {location} needs a table."))?;
    known_keys(flag.keys(), &["action", "value"], location)?;
    let action = match string(flag, "action", location)?.as_deref() {
        Some("keep") => ResumeAction::Keep,
        Some("drop") => ResumeAction::Drop,
        Some("refuse") => ResumeAction::Refuse,
        _ => return Err(format!("Flag {name:?} in {location} needs keep, drop, or refuse.")),
    };
    let value = flag.get("value").and_then(toml::Value::as_bool).ok_or_else(|| {
        format!("Flag {name:?} in {location} must declare whether it takes a value.")
    })?;
    Ok(ResumeFlag { action, value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_toml_parses_top_level_rules_and_rejects_unknown_keys() {
        let rules = r#"
            [[rules]]
            command = "pi"
            executable = "/opt/homebrew/bin/pi"
            directory = "/src/work"
            [rules.flags]
            "--session" = { action = "keep", value = true }
        "#;
        let parsed = parse_resume_rules(rules).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].command, "pi");
        assert_eq!(parsed[0].executable, PathBuf::from("/opt/homebrew/bin/pi"));
        assert_eq!(parsed[0].directory, PathBuf::from("/src/work"));

        assert!(parse_resume_rules("").unwrap().is_empty());
        assert!(parse_resume_rules(&rules.replace("action", "actoin")).is_err());
        assert!(parse_resume_rules("[[resume.rules]]\ncommand = \"pi\"\n").is_err());

        let in_config = rules
            .replace("[[rules]]", "[[resume.rules]]")
            .replace("[rules.flags]", "[resume.rules.flags]");
        let error = super::super::parse(&in_config).unwrap_err();
        assert!(error.contains("resume.toml"), "{error}");
    }
}
