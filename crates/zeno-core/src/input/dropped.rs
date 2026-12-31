//! What a file dropped on a pane types: its path, escaped so a shell reads it as one word.
//!
//! The escaping is Ghostty's (`Ghostty.Shell.escape` in its macOS app, at the pinned commit), so a
//! path reads the same in a Zeno pane as in Ghostty, local or remote. Control characters are
//! refused rather than escaped: a backslash before a newline still ends the line in most shells.

const ESCAPED: &str = "\\ ()[]{}<>\"'`!#$&;|*?\t";

/// One dropped path, escaped.
pub fn escaped_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("a dropped file has an empty path".into());
    }
    if path.chars().any(|character| character.is_control() && character != '\t') {
        return Err("a dropped file's path holds a line break or control character".into());
    }
    let mut escaped = String::with_capacity(path.len() + 8);
    for character in path.chars() {
        if ESCAPED.contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    Ok(escaped)
}

/// Every dropped path, escaped, each with a space after it, so that what is dropped or typed next
/// is a word of its own.
pub fn dropped_paths(paths: &[String]) -> Result<String, String> {
    if paths.is_empty() {
        return Err("nothing was dropped".into());
    }
    paths.iter().map(|path| Ok(escaped_path(path)? + " ")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_specials_are_escaped_as_ghostty_escapes_them() {
        assert_eq!(
            escaped_path("/Users/o'neil/My Files/a$b`c\"d\\e!(1)&x;y|z*?#[].png").unwrap(),
            r#"/Users/o\'neil/My\ Files/a\$b\`c\"d\\e\!\(1\)\&x\;y\|z\*\?\#\[\].png"#
        );
        assert_eq!(escaped_path("/tmp/{a}<b>\tc").unwrap(), "/tmp/\\{a\\}\\<b\\>\\\tc");
        assert_eq!(escaped_path("/tmp/plain-name_1.txt").unwrap(), "/tmp/plain-name_1.txt");
    }

    #[test]
    fn line_breaks_and_controls_are_refused() {
        assert!(escaped_path("/tmp/a\nrm -rf ~").is_err());
        assert!(escaped_path("/tmp/a\rb").is_err());
        assert!(escaped_path("/tmp/a\u{1b}[31m").is_err());
        assert!(escaped_path("").is_err());
    }

    #[test]
    fn a_space_follows_each_path() {
        let paths = ["/tmp/a b".to_string(), "/tmp/c".to_string()];
        assert_eq!(dropped_paths(&paths).unwrap(), "/tmp/a\\ b /tmp/c ");
        assert_eq!(dropped_paths(&paths[1..]).unwrap(), "/tmp/c ");
        assert!(dropped_paths(&[]).is_err());
        assert!(dropped_paths(&["/ok".into(), "/bad\n".into()]).is_err());
    }
}
