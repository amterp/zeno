use std::path::{Path, PathBuf};

/// What installing one harness's adapter takes: the harness's own commands, run in order, and
/// what is left for the person afterwards, a line each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub commands: Vec<Step>,
    pub then: Vec<String>,
}

/// One of a harness's own commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub words: Vec<String>,
}

impl Step {
    pub fn line(&self) -> String {
        self.words.iter().map(|word| shell_word(word)).collect::<Vec<_>>().join(" ")
    }
}

impl Plan {
    pub fn printed(&self) -> Vec<String> {
        self.commands.iter().map(Step::line).collect()
    }
}

/// Where the adapters ship beside an executable of Muster's: a bundle keeps them in its
/// `Resources`, and every other layout - `./dev`'s staging, an install on an SSH machine - beside
/// the executable itself. The daemon runs from a helper application inside the app's
/// `Contents/Library/`, and its adapters are the app's.
pub fn extras_beside(executable: &Path) -> PathBuf {
    let named = |path: Option<&Path>, name: &str| {
        path.and_then(Path::file_name).is_some_and(|file| file == name)
    };
    let directory = executable.parent().unwrap_or(Path::new("/"));
    let contents = directory.parent();
    if !(named(Some(directory), "MacOS") && named(contents, "Contents")) {
        return directory.join("extras");
    }
    let contents = contents.unwrap_or(directory);
    let library = contents.parent().and_then(Path::parent);
    let app_contents = library.and_then(Path::parent);
    let bundle = match (named(library, "Library"), named(app_contents, "Contents")) {
        (true, true) => app_contents.unwrap_or(contents),
        _ => contents,
    };
    bundle.join("Resources").join("extras")
}

/// `text` as one word a POSIX shell reads back unchanged, for a command printed to be pasted:
/// as it is when it needs no quoting, which is every path Muster makes, and single-quoted
/// otherwise.
pub fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c));
    if plain { text.to_string() } else { format!("'{}'", text.replace('\'', "'\\''")) }
}
