//! `muster theme list`: every theme a name in `config.toml` can choose, where the one in use
//! comes from, and what it shadows, read as the app reads them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use muster_core::config::{ThemeOffer, ThemeSource, theme_offers};
use serde_json::{Value, json};

use crate::Trouble;
use crate::render::{NAME, QUIET};

pub(crate) fn list(environment: &BTreeMap<String, String>, json: bool) -> Result<String, Trouble> {
    let home = crate::environment::muster_home(environment);
    let offers = theme_offers(home.as_deref().map(Path::new)).map_err(Trouble::Refused)?;
    Ok(if json { list_json(&offers).to_string() } else { list_text(&offers) })
}

/// Whether two packages offer the name and nothing over them does, so the name chooses nothing.
fn ambiguous(offered: &[ThemeOffer]) -> bool {
    let packages = offered.iter().filter(|offer| matches!(offer.source, ThemeSource::Package(_)));
    packages.count() > 1 && offered.last().is_some_and(|offer| offer.source != ThemeSource::Local)
}

fn describe(offer: &ThemeOffer) -> String {
    let at = offer.path.as_ref().map(|path| path.display().to_string()).unwrap_or_default();
    match &offer.source {
        ThemeSource::BuiltIn => "built in".to_string(),
        ThemeSource::Package(package) => format!("package {package} at {at}"),
        ThemeSource::Local => at,
    }
}

fn list_text(offers: &BTreeMap<String, Vec<ThemeOffer>>) -> String {
    let width = offers.keys().map(String::len).max().unwrap_or(0);
    let mut text = String::new();
    for (name, offered) in offers {
        let Some((in_use, below)) = offered.split_last() else { continue };
        let _ = writeln!(
            text,
            "{}{name:width$}{}  {}",
            NAME.render(),
            NAME.render_reset(),
            describe(in_use)
        );
        let quiet = |text: &mut String, line: String| {
            let _ =
                writeln!(text, "{:width$}  {}{line}{}", "", QUIET.render(), QUIET.render_reset());
        };
        if ambiguous(offered) {
            quiet(
                &mut text,
                "offered by more than one package, so choose it by its file's path".into(),
            );
        }
        for shadowed in below.iter().rev() {
            quiet(&mut text, format!("shadows {}", describe(shadowed)));
        }
    }
    text
}

fn offer_json(offer: &ThemeOffer) -> Value {
    let mut listed = match &offer.source {
        ThemeSource::BuiltIn => json!({ "source": "built-in" }),
        ThemeSource::Package(package) => json!({ "source": "package", "package": package }),
        ThemeSource::Local => json!({ "source": "local" }),
    };
    if let Some(path) = &offer.path {
        listed["path"] = json!(path.display().to_string());
    }
    listed
}

fn list_json(offers: &BTreeMap<String, Vec<ThemeOffer>>) -> Value {
    let themes: Vec<Value> = offers
        .iter()
        .filter_map(|(name, offered)| {
            let (in_use, below) = offered.split_last()?;
            let mut listed = offer_json(in_use);
            listed["name"] = json!(name);
            listed["ambiguous"] = json!(ambiguous(offered));
            listed["shadowed"] = below.iter().rev().map(offer_json).collect();
            Some(listed)
        })
        .collect();
    json!({ "themes": themes })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn offer(source: ThemeSource, path: Option<&str>) -> ThemeOffer {
        ThemeOffer { source, path: path.map(PathBuf::from) }
    }

    #[test]
    fn each_theme_says_where_it_comes_from_and_what_it_shadows() {
        let package =
            |label: &str, path: &str| offer(ThemeSource::Package(label.into()), Some(path));
        let offers: BTreeMap<String, Vec<ThemeOffer>> = [
            (
                "gruvbox-dark".to_string(),
                vec![
                    offer(ThemeSource::BuiltIn, None),
                    package("widgets@0123456789ab", "/p/w/g.toml"),
                ],
            ),
            (
                "custom".to_string(),
                vec![
                    package("a@111111111111", "/p/a/c.toml"),
                    package("b@222222222222", "/p/b/c.toml"),
                ],
            ),
            ("mine".to_string(), vec![offer(ThemeSource::Local, Some("/h/themes/mine.toml"))]),
        ]
        .into_iter()
        .collect();
        let text = anstream::adapter::strip_str(&list_text(&offers)).to_string();
        assert_eq!(
            text,
            "custom        package b@222222222222 at /p/b/c.toml\n              offered by more \
             than one package, so choose it by its file's path\n              shadows package \
             a@111111111111 at /p/a/c.toml\ngruvbox-dark  package widgets@0123456789ab at \
             /p/w/g.toml\n              shadows built in\nmine          /h/themes/mine.toml\n"
        );
        let json = list_json(&offers);
        assert_eq!(json["themes"][1]["source"], "package");
        assert_eq!(json["themes"][1]["shadowed"][0]["source"], "built-in");
        assert_eq!(json["themes"][0]["ambiguous"], true);
    }
}
