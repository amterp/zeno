use conformance::{CaseError, Conformance, Outcome};
use serde_json::{Value, json};
use zeno_core::canvas::{
    self, CanvasDocument, CanvasDocumentKind, CanvasImageType, CanvasPolicy, CanvasPolicyMode,
    CanvasScroll, ScriptError, ScriptErrorKind, ScriptErrors,
};

#[test]
fn canvas_conformance() {
    let corpus = Conformance::load("canvas.json");
    assert_eq!(corpus.run(render_case), corpus.cases.len());
}

fn markdown_page(source: &str) -> String {
    let document = CanvasDocument {
        kind: CanvasDocumentKind::Markdown,
        bytes: source.into(),
        title: "Plan".into(),
        daemon: String::new(),
    };
    canvas::render(&document, CanvasPolicyMode::default()).unwrap().html
}

/// Documents agents write often start with YAML front matter. `CommonMark` reads it as a rule and
/// a heading holding every field.
#[test]
fn a_markdown_canvas_hides_front_matter() {
    let shown = markdown_page("# Plan\n");
    for front_matter in [
        "---\ntitle: Release plan\nowner: sam\n---\n",
        "---\r\ntitle: Release plan\r\n---\r\n\r\n",
        "\u{feff}--- \ntitle: Release plan\n---\t\n",
        "---\nsummary: >-\n  one\n\n  two\ntags: # by hand\n- lexer\n---\n",
        "---\n# set by the release script\ntags:\n  - parser\n- lexer\nnote: |\n  one\n\n  two\n---\n",
        "---\nrelease:\n  owner: sam\n  tags:\n    - parser\n    - name: lexer\n      kind: core\n---\n",
        "---\nrelease:\n  notes: |\n    # One\n    1. two: three\n\n    > four\n  owner: sam\n---\n",
        "---\nnotes: |\n  # One\n  - two\n  1. three: four\n  ```\n---\n",
    ] {
        assert_eq!(markdown_page(&format!("{front_matter}# Plan\n")), shown, "{front_matter:?}");
    }
    assert_eq!(markdown_page("---\ntitle: Release plan\n---"), markdown_page(""));
}

#[test]
fn a_markdown_canvas_draws_every_other_rule() {
    for source in [
        "---\n\ntitle: a rule and a paragraph\n\n---\n",
        "---\ntitle: never closed\n",
        "---\njust a line\n---\n",
        "---\nNote to all: this is prose\n---\n",
        "---\ntitle: fields\nand then prose\n---\n",
        "---\n---\n",
        "\n---\ntitle: not on the first line\n---\n",
        "Intro\n\n---\ntitle: further down\n---\n",
    ] {
        assert!(markdown_page(source).contains("<hr"), "{source:?}");
    }
}

/// Two rules around text that only resembles fields are drawn with all of it: front matter shown
/// is clutter, and a section taken for it is lost to the reader.
#[test]
fn a_markdown_canvas_draws_a_section_between_two_rules() {
    for source in [
        "---\nStatus: Ready\n\n- Smoke tests passed\n\n---\n# Next\n",
        "---\nStatus: Ready\n- Smoke tests passed\n---\n# Next\n",
        "---\nStatus: Ready\n  - Smoke tests passed\n---\n# Next\n",
        "---\nStatus:\n\n- Smoke tests passed\n\n---\n# Next\n",
        "---\nStatus: Ready\n\n  Smoke tests passed\n---\n# Next\n",
        "---\nStatus: Ready\n\nSmoke: tests passed\n---\n# Next\n",
        "---\nStatus: Ready\n\n# Smoke tests passed\n---\n# Next\n",
        "---\nSmoke: tests passed\n\n---\n# Next\n",
    ] {
        let page = markdown_page(source);
        for kept in ["<hr", "Smoke", "tests passed", "Next"] {
            assert!(page.contains(kept), "{source:?} lost {kept:?}");
        }
    }
}

/// An indented line is part of a field only where YAML needs it to be. After a field with a value,
/// and in any form YAML does not have, it is likelier a reader's text.
#[test]
fn a_markdown_canvas_draws_indented_text_between_two_rules() {
    for line in [
        "- Smoke: passed",
        "* Smoke: passed",
        "+ Smoke: passed",
        "1. Smoke: passed",
        "1) Smoke: passed",
        "Smoke: passed",
        "Smoke passed",
        "# Smoke passed",
        "> Smoke passed",
        "```\nSmoke passed\n```",
    ] {
        for indent in 1..=4 {
            let indented = format!("{:indent$}{line}", "");
            let mut openings = vec!["Status: Ready"];
            if !line.starts_with("- ") && !line.starts_with("Smoke:") {
                openings.push("Status:");
            }
            for opening in openings {
                let source = format!("---\n{opening}\n{indented}\n---\n# Next\n");
                let page = markdown_page(&source);
                for kept in ["Status", "Smoke", "passed", "Next"] {
                    assert!(page.contains(kept), "{source:?} lost {kept:?}");
                }
            }
        }
    }
}

fn render_case(given: &Value) -> Outcome {
    let kind = match given["kind"].as_str() {
        Some("markdown") => CanvasDocumentKind::Markdown,
        Some("html") => CanvasDocumentKind::Html,
        Some("png") => CanvasDocumentKind::Image(CanvasImageType::Png),
        Some("svg") => CanvasDocumentKind::Image(CanvasImageType::Svg),
        Some("url") => CanvasDocumentKind::Url,
        _ => return Err(CaseError::new("unknown canvas kind")),
    };
    let bytes = match &given["body"] {
        Value::String(text) => text.as_bytes().to_vec(),
        Value::Array(bytes) => bytes
            .iter()
            .map(|byte| {
                byte.as_u64()
                    .and_then(|byte| u8::try_from(byte).ok())
                    .ok_or_else(|| CaseError::new("body must contain bytes"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(CaseError::new("body must be text or bytes")),
    };
    let title = given["title"].as_str().ok_or_else(|| CaseError::new("missing title"))?.into();
    let mode = match given.get("canvas_policy") {
        None => CanvasPolicyMode::default(),
        Some(name) => name
            .as_str()
            .and_then(CanvasPolicyMode::from_name)
            .ok_or_else(|| CaseError::new("canvas_policy must be one of its three values"))?,
    };
    let page =
        match canvas::render(&CanvasDocument { kind, bytes, title, daemon: String::new() }, mode) {
            Ok(page) => page,
            Err(error) => return Ok(json!({ "invalid_utf8_at": error.valid_up_to() })),
        };
    let html = if kind == CanvasDocumentKind::Html || page.url.is_some() {
        page.html
    } else {
        let (before, _, after) = split_stylesheet(&page.html)?;
        format!("{before}<style></style>{after}")
    };
    let url = page.url.clone();
    let mut rendered = json!({
        "html": html,
        "policy": {
            "load_schemes": page.policy.load_schemes,
            "external_link_schemes": page.policy.external_link_schemes,
            "scripts_enabled": page.policy.scripts_enabled,
            "allow_network": page.policy.allow_network,
            "lockdown_mode": page.policy.lockdown_mode,
            "bridge_enabled": page.policy.bridge_enabled,
            "allow_navigation": page.policy.allow_navigation,
            "persistent_store": page.policy.persistent_store
        }
    });
    if let Some(url) = url {
        rendered["url"] = url.into();
    }
    Ok(rendered)
}

fn split_stylesheet(html: &str) -> Result<(&str, &str, &str), CaseError> {
    let (before, rest) = html
        .split_once("<style>")
        .filter(|(head, _)| !head.contains("</head>"))
        .ok_or_else(|| CaseError::new("missing canvas stylesheet in the head"))?;
    let (style, after) =
        rest.split_once("</style>").ok_or_else(|| CaseError::new("unclosed stylesheet"))?;
    Ok((before, style, after))
}

#[test]
fn theme_and_image_controls_are_defined_in_the_page() {
    let markdown = canvas::render(
        &CanvasDocument {
            kind: CanvasDocumentKind::Markdown,
            bytes: Vec::new(),
            title: String::new(),
            daemon: String::new(),
        },
        CanvasPolicyMode::default(),
    )
    .unwrap();
    let (_, style, _) = split_stylesheet(&markdown.html).unwrap();
    for variable in [
        "background",
        "foreground",
        "accent",
        "font",
        "mono",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
    ] {
        assert!(
            style.contains(&format!("var(--zeno-{variable},")),
            "missing fallback for {variable}"
        );
    }

    let image = canvas::render(
        &CanvasDocument {
            kind: CanvasDocumentKind::Image(CanvasImageType::Svg),
            bytes: b"<svg/>".to_vec(),
            title: String::new(),
            daemon: String::new(),
        },
        CanvasPolicyMode::default(),
    )
    .unwrap();
    let (_, style, _) = split_stylesheet(&image.html).unwrap();
    assert!(style.contains("place-items: center"));
    assert!(style.contains("inline-size: 100%"));
    assert!(style.contains("block-size: 100vh"));
    assert!(style.contains("object-fit: scale-down"));
    assert!(style.contains("#actual-size:checked + label img"));
    assert!(style.contains("#actual-size:focus-visible + label"));
}

#[test]
fn remote_page_resources_names_network_scripts_and_stylesheets() {
    let page = r#"<!doctype html><HTML><head>
        <SCRIPT SRC="https://cdn.example/chart.js"></SCRIPT>
        <script src=//cdn.example/protocol-relative.js defer></script>
        <script type=module src='HTTP://cdn.example/module.js'></script>
        <link rel="preload stylesheet" href=" https://fonts.example/css ">
        <Link Href="https://cdn.example/after-href.css" REL=StyleSheet>
        </head></html>"#;
    assert_eq!(
        canvas::remote_page_resources(page),
        [
            "https://cdn.example/chart.js",
            "//cdn.example/protocol-relative.js",
            "HTTP://cdn.example/module.js",
            "https://fonts.example/css",
            "https://cdn.example/after-href.css",
        ],
    );
}

#[test]
fn remote_page_resources_ignores_what_the_page_carries_or_never_loads() {
    let page = r#"<html><head>
        <script>const tag = '<script src="https://inside.example/a.js">';</script>
        <style>a::after { content: "<link rel=stylesheet href=https://inside.example/b.css>" }</style>
        <!-- <script src="https://commented.example/c.js"></script> -->
        <script src="chart.js"></script>
        <script src="data:text/javascript,1"></script>
        <script src="httpsish/x.js"></script>
        <scriptx src="https://not-a-script.example/d.js"></scriptx>
        <script-preview src="https://custom-element.example/d.js"></script-preview>
        <textarea><link rel=stylesheet href=https://textarea.example/demo.css></textarea>
        <textarea></textarea-example><script src="https://textarea.example/e.js"></script></textarea>
        <title><script src="https://title.example/t.js"></script></title>
        <link rel="icon" href="https://icon.example/e.png">
        <link rel="preload" href="https://preload.example/f.css">
        <img src="https://image.example/g.png">
        <p>1 < 2 and a <a href="https://link.example">link</a></p>
        <script src></script><link rel=stylesheet><script src=
        </head></html>"#;
    assert_eq!(canvas::remote_page_resources(page), Vec::<&str>::new());
}

#[test]
fn remote_page_resources_reads_a_cut_off_tag_and_a_stray_equals_sign() {
    assert_eq!(
        canvas::remote_page_resources("<p>é</p><script src='https://cdn.example/é.js"),
        ["https://cdn.example/é.js"],
    );
    assert_eq!(
        canvas::remote_page_resources(
            "<script = src=https://x.example/a.js =src=https://y.example"
        ),
        ["https://x.example/a.js"],
    );
}

#[test]
fn remote_page_resources_reads_a_document_of_stray_brackets_in_one_pass() {
    // Each `<` here starts no tag. Searching past every one for the end of a name was quadratic:
    // about a second for 32 KiB, so minutes for this, and hours at the 12 MiB document limit.
    let page = "<1<!<-".repeat(512 * 1024 / 6);
    let started = std::time::Instant::now();
    assert_eq!(canvas::remote_page_resources(&page), Vec::<&str>::new());
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
}

/// Every row of the policy: four kinds of document under each `canvas_policy`. Written out
/// rather than computed, so a change to any cell is a change to this table.
#[test]
fn the_policy_gives_only_an_html_document_what_its_mode_allows() {
    use CanvasPolicyMode::{NoScripts, Offline, Unrestricted};
    const NOTHING: [bool; 6] = [false; 6];
    // scripts, network, lockdown, bridge, navigation, persistent store
    let html = [
        (Unrestricted, [true, true, false, true, false, false]),
        (Offline, [true, false, true, false, false, false]),
        (NoScripts, NOTHING),
    ];
    // A page from the web never gets the bridge, and under any other mode it is not loaded.
    let url = [
        (Unrestricted, [true, true, false, false, true, true]),
        (Offline, NOTHING),
        (NoScripts, NOTHING),
    ];
    let built_by_zeno = [
        CanvasDocumentKind::Markdown,
        CanvasDocumentKind::Image(CanvasImageType::Png),
        CanvasDocumentKind::Image(CanvasImageType::Svg),
    ];
    let rows = html
        .into_iter()
        .map(|(mode, row)| (CanvasDocumentKind::Html, mode, row))
        .chain(url.into_iter().map(|(mode, row)| (CanvasDocumentKind::Url, mode, row)))
        .chain(
            built_by_zeno
                .into_iter()
                .flat_map(|kind| CanvasPolicyMode::ALL.map(|mode| (kind, mode, NOTHING))),
        );
    let mut checked = 0;
    for (kind, mode, row) in rows {
        let policy = CanvasPolicy::for_document(kind, mode);
        assert_eq!(
            [
                policy.scripts_enabled,
                policy.allow_network,
                policy.lockdown_mode,
                policy.bridge_enabled,
                policy.allow_navigation,
                policy.persistent_store,
            ],
            row,
            "{kind:?} under {mode:?}"
        );
        assert_eq!(policy.external_link_schemes, ["http", "https", "mailto"]);
        assert!(
            !policy
                .load_schemes
                .iter()
                .any(|scheme| ["http", "https", "ws", "wss", "file"].contains(scheme))
        );
        checked += 1;
    }
    assert_eq!(checked, 15);
}

fn html(body: &str) -> CanvasDocument {
    CanvasDocument {
        kind: CanvasDocumentKind::Html,
        bytes: body.as_bytes().to_vec(),
        title: String::new(),
        daemon: String::new(),
    }
}

#[test]
fn remote_resources_note_names_the_first_url_the_rest_and_the_setting_that_blocks_them() {
    let one = html(r#"<script src="https://cdn.example/a.js"></script>"#);
    assert_eq!(
        canvas::remote_resources_note(&one, CanvasPolicyMode::Offline).as_deref(),
        Some(
            "this page loads https://cdn.example/a.js from the network, which `canvas_policy = \
             \"offline\"` blocks; put its scripts and stylesheets in the document instead"
        ),
    );
    let three = html(concat!(
        r#"<script src="https://cdn.example/a.js"></script>"#,
        r#"<script src="https://cdn.example/b.js"></script>"#,
        r#"<link rel="stylesheet" href="https://cdn.example/c.css">"#,
    ));
    let note = canvas::remote_resources_note(&three, CanvasPolicyMode::NoScripts).unwrap();
    assert!(note.starts_with("this page loads https://cdn.example/a.js and 2 more from"), "{note}");
    assert!(note.contains(r#"`canvas_policy = "no-scripts"`"#), "{note}");
}

#[test]
fn remote_resources_note_escapes_control_characters_in_the_url() {
    let page = html("<script src=\"https://cdn.example/\x1b[2J\n.js\"></script>");
    let note = canvas::remote_resources_note(&page, CanvasPolicyMode::Offline).unwrap();
    assert!(note.starts_with(r"this page loads https://cdn.example/\u{1b}[2J\n.js from"), "{note}");
}

/// The note explains a blank page, so it is said only where the page is kept off the network:
/// never under `unrestricted`, where the script loads, and never for a Markdown document,
/// whose text is shown rather than run.
#[test]
fn remote_resources_note_is_only_for_an_html_page_kept_off_the_network() {
    let linked = r#"<script src="https://cdn.example/a.js"></script>"#;
    assert_eq!(canvas::remote_resources_note(&html(linked), CanvasPolicyMode::Unrestricted), None);
    for mode in CanvasPolicyMode::ALL {
        assert_eq!(canvas::remote_resources_note(&html("<script>1</script>"), mode), None);
        let markdown = CanvasDocument { kind: CanvasDocumentKind::Markdown, ..html(linked) };
        assert_eq!(canvas::remote_resources_note(&markdown, mode), None);
    }
}

#[test]
fn only_a_url_canvas_names_the_machine_of_its_address() {
    use zeno_core::canvas::CanvasKind;
    let on = |kind, body: &str, daemon: &str| {
        CanvasDocument::from_parts(kind, body.into(), String::new(), "", daemon.to_string())
    };
    let url = "http://localhost:3000/";
    assert_eq!(on(CanvasKind::Url, url, "d2").unwrap().daemon, "d2");
    for (kind, body, daemon) in [
        (CanvasKind::Markdown, "# Hi", "d2"),
        (CanvasKind::Html, "<p>", "d2"),
        (CanvasKind::Url, url, "d\n2"),
        (CanvasKind::Url, url, &"d".repeat(257)),
    ] {
        assert!(on(kind, body, daemon).is_err(), "{kind:?} on {daemon:?}");
    }
}

#[test]
fn a_url_canvas_takes_only_a_url_zeno_open_would_take() {
    use zeno_core::canvas::CanvasKind;
    let url = |body: &[u8], media_type: &str| {
        let (body, title, daemon) = (body.to_vec(), String::new(), String::new());
        CanvasDocument::from_parts(CanvasKind::Url, body, title, media_type, daemon)
    };
    let document = url(b"https://example.com/a?b=1#c", "").unwrap();
    assert_eq!(document.kind, CanvasDocumentKind::Url);
    assert_eq!(document.bytes, b"https://example.com/a?b=1#c");
    assert!(url(b"http://localhost:3000/", "").is_ok());

    let long = format!("https://example.com/{}", "a".repeat(8192));
    for body in [
        &b"ftp://example.com/"[..],
        b"file:///etc/passwd",
        b"javascript:alert(1)",
        b"https://user:secret@example.com/",
        b"example.com",
        b"",
        b"https://example.com/\xff",
        long.as_bytes(),
    ] {
        let refusal = url(body, "").unwrap_err();
        assert!(
            refusal.starts_with("a URL canvas takes an http:// or https:// URL: "),
            "{refusal}"
        );
        assert!(!refusal.contains("secret") && !refusal.contains("passwd"), "{refusal}");
        // The reason is about the URL, whichever command would also have refused it.
        assert!(!refusal.contains("zeno open"), "{refusal}");
    }
    assert_eq!(
        url(b"ftp://example.com/", "").unwrap_err(),
        "a URL canvas takes an http:// or https:// URL: 'ftp:' URLs are refused"
    );
    assert_eq!(
        url(b"https://example.com/", "image/png").unwrap_err(),
        "a Markdown, HTML or URL canvas has no image type"
    );
}

#[test]
fn a_refused_url_canvas_draws_no_url_and_names_the_setting() {
    let document = CanvasDocument {
        kind: CanvasDocumentKind::Url,
        bytes: b"https://example.com/private?token=abc".to_vec(),
        title: "Docs".into(),
        daemon: String::new(),
    };
    for mode in [CanvasPolicyMode::Offline, CanvasPolicyMode::NoScripts] {
        let page = canvas::render(&document, mode).unwrap();
        assert_eq!(page.url, None);
        assert!(!page.html.contains("example.com") && !page.html.contains("token"));
        assert!(page.html.contains(&format!("canvas_policy = \"{}\"", mode.name())));
        assert_eq!(
            canvas::url_refusal(mode).unwrap(),
            format!("canvas_policy = \"{}\" in config.toml allows no URL canvas", mode.name())
        );
    }
    assert_eq!(canvas::url_refusal(CanvasPolicyMode::Unrestricted), None);
}

/// A script error is reported by its line in the page. An HTML document is served as written,
/// and a fragment gets a head put before it: that head must add no line of its own, or every
/// line an agent is told would be off from the file it wrote.
#[test]
fn an_html_page_keeps_the_line_numbers_of_the_document_as_written() {
    let fragment = "<p>one</p>\n<script>\nlet = ;\n</script>\n";
    for source in [fragment.to_string(), format!("<!doctype html>\n{fragment}")] {
        let mut document = html(&source);
        document.title = "A \"title\" <with> marks".into();
        let page = canvas::render(&document, CanvasPolicyMode::Unrestricted).unwrap().html;
        let at = page.find(&source).expect("the page holds the document as written");
        assert!(!page[..at].contains('\n'), "{:?} comes before the document", &page[..at]);
    }
}

fn script_error(message: &str, line: u32) -> ScriptError {
    ScriptError {
        kind: ScriptErrorKind::Exception,
        message: message.into(),
        line,
        column: 1,
        source: String::new(),
    }
}

/// What a page says went wrong is the page's to choose, so what is kept of it is bounded: 20
/// different errors, with each string cut at a character's edge.
#[test]
fn script_errors_are_held_to_a_count_and_a_size() {
    let long =
        ScriptError { message: "é".repeat(600), source: "s".repeat(3000), ..script_error("", 1) };
    let mut reported = vec![long, script_error("twice", 2), script_error("twice", 2)];
    reported.extend((0..18).map(|at| script_error("more", 10 + at)));
    let exactly = ScriptErrors { errors: reported.clone(), truncated: false }.held();
    assert_eq!(exactly.errors.len(), 20);
    assert!(!exactly.truncated, "20 different errors are all kept");
    assert_eq!(exactly.errors[0].message.len(), ScriptErrors::MOST_MESSAGE_BYTES);
    assert_eq!(exactly.errors[0].message, "é".repeat(512));
    assert_eq!(exactly.errors[0].source.len(), ScriptErrors::MOST_SOURCE_BYTES);
    assert_eq!(exactly.errors[1..3], [script_error("twice", 2), script_error("more", 10)]);
    assert_eq!(exactly.clone().held(), exactly, "holding what is already held changes nothing");

    reported.push(script_error("one too many", 99));
    let over = ScriptErrors { errors: reported, truncated: false }.held();
    assert_eq!(over.errors, exactly.errors);
    assert!(over.truncated);

    let said = ScriptErrors { errors: Vec::new(), truncated: true }.held();
    assert!(said.truncated, "a sender that already cut its list is believed");
}

#[test]
fn a_scroll_is_to_one_place_or_by_pages() {
    let to = |place: &str| CanvasScroll::parse(place, None);
    assert_eq!(to("top"), Ok(CanvasScroll::YCssPx(0.0)));
    assert_eq!(to("bottom"), Ok(CanvasScroll::YCssPx(f64::MAX)));
    assert_eq!(to("1200.5"), Ok(CanvasScroll::YCssPx(1200.5)));
    // Rust reads these two as numbers, and a page can have elements of either name.
    for selector in ["#results > h2", "nan", "infinity"] {
        assert_eq!(to(selector), Ok(CanvasScroll::Selector(selector.into())));
    }
    assert_eq!(CanvasScroll::parse("", Some(-0.5)), Ok(CanvasScroll::Pages(-0.5)));
    for (place, pages) in [
        ("", None),
        (" ", None),
        ("-5", None),
        ("top", Some(1.0)),
        ("", Some(0.0)),
        ("", Some(f64::NAN)),
        ("", Some(f64::INFINITY)),
    ] {
        assert!(CanvasScroll::parse(place, pages).is_err(), "{place:?} {pages:?}");
    }
}

#[test]
fn markdown_keeps_generic_types_and_known_html_tags() {
    let source = concat!(
        "Returns Vec<String>, Option<i32>, Vec<S>, Vec<A>, Option<ID>, Vec<Math>, and Result<Option, Error>.\n\n",
        "<String>\n\n",
        "<details>\n<summary>More</summary>\n\n",
        "Inside details: Map<Key, u64>.\n\n",
        "</details>\n\n",
        "<center>Centered<BR><DIV>Caps</DIV></center>\n\n",
        "<svg viewBox=\"0 0 10 10\"><path d=\"M0 0h9\"/></svg>\n\n",
        "<svg viewBox=\"0 0 10 10\"\n  width=\"10\">\n\n<circle cx=\"5\" cy=\"5\" r=\"4\"/>\n</svg>\n\n",
        "<math><msup><mi>x</mi><mn>2</mn></msup></math>\n\n",
        "After svg and math: Vec<u8>.\n",
    );
    let page = canvas::render(
        &CanvasDocument {
            kind: CanvasDocumentKind::Markdown,
            bytes: source.as_bytes().to_vec(),
            title: "Types".into(),
            daemon: String::new(),
        },
        CanvasPolicyMode::default(),
    )
    .unwrap();
    assert!(page.html.contains("Vec&lt;String&gt;"), "{}", page.html);
    assert!(page.html.contains("Option&lt;i32&gt;"), "{}", page.html);
    assert!(page.html.contains("Vec&lt;S&gt;"), "{}", page.html);
    assert!(page.html.contains("Vec&lt;A&gt;"), "{}", page.html);
    assert!(page.html.contains("Option&lt;ID&gt;"), "{}", page.html);
    assert!(page.html.contains("Vec&lt;Math&gt;"), "{}", page.html);
    assert!(page.html.contains("Result&lt;Option, Error&gt;"), "{}", page.html);
    assert!(page.html.contains("&lt;String&gt;"), "{}", page.html);
    assert!(page.html.contains("<details>"), "{}", page.html);
    assert!(page.html.contains("<summary>More</summary>"), "{}", page.html);
    assert!(page.html.contains("Map&lt;Key, u64&gt;"), "{}", page.html);
    assert!(page.html.contains("</details>"), "{}", page.html);
    assert!(page.html.contains("<center>Centered<BR><DIV>Caps</DIV></center>"), "{}", page.html);
    assert!(
        page.html.contains("<svg viewBox=\"0 0 10 10\"><path d=\"M0 0h9\"/></svg>"),
        "{}",
        page.html
    );
    assert!(page.html.contains("<circle cx=\"5\" cy=\"5\" r=\"4\"/>"), "{}", page.html);
    assert!(page.html.contains("<math><msup><mi>x</mi><mn>2</mn></msup></math>"), "{}", page.html);
    assert!(page.html.contains("Vec&lt;u8&gt;"), "{}", page.html);
}
