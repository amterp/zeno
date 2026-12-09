//! Theme names and paths in a config file, resolved as the window resolves them
//! (`muster_core::config::resolve_theme`), against a real Muster home.

use std::fs;

use muster_core::config::{Surroundings, parse_with_theme, resolve_theme};

#[test]
fn names_and_paths_resolve_at_the_config_edge() {
    let daemon = muster_harness::Daemon::start_built();
    let home = daemon.root();
    let muster_home = home.join(".muster");
    let config = home.join("config.toml");
    let install = |relative: &str, foreground: &str| {
        let path = home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("[colors]\nforeground = {foreground:?}\n")).unwrap();
    };
    install(".muster/themes/tokyo-night.toml", "#123456");
    let package = |name: &str| {
        let record = muster_core::packages::Record {
            name: name.into(),
            source: "/src".into(),
            path: None,
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            replaces: Vec::new(),
        };
        let path = muster_home.join("packages").join(name).join(muster_core::packages::RECORD);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, record.to_toml()).unwrap();
    };
    package("example");
    install(".muster/packages/example/themes/custom.toml", "#234567");
    install(".muster/packages/example/themes/gruvbox-dark.toml", "#abcdef");
    install("custom.toml", "#345678");
    install("upper.TOML", "#56789a");

    let load_config = |selection: &str| {
        parse_with_theme(&format!("theme = {selection:?}"), |name| {
            resolve_theme(
                name,
                &config,
                &Surroundings {
                    muster_home: Some(&muster_home),
                    home: Some(home),
                    built_in_plugins: None,
                },
            )
        })
    };
    for (selection, expected) in [
        ("tokyo-night", "#123456"),
        ("catppuccin-latte", "#4c4f69"),
        ("gruvbox-dark", "#abcdef"),
        ("custom", "#234567"),
        ("custom.toml", "#345678"),
        ("upper.TOML", "#56789a"),
        ("~/custom.toml", "#345678"),
        (home.join("custom.toml").to_str().unwrap(), "#345678"),
    ] {
        let config = load_config(selection).unwrap();
        assert_eq!(config.appearance.colors.foreground.unwrap().to_string(), expected);
    }

    package("other");
    install(".muster/packages/other/themes/custom.toml", "#456789");
    let error = load_config("custom").unwrap_err();
    assert!(error.contains("example") && error.contains("other") && error.contains("file path"));
    install(".muster/themes/custom.toml", "#56789b");
    let local = load_config("custom").unwrap();
    assert_eq!(local.appearance.colors.foreground.unwrap().to_string(), "#56789b");
}
