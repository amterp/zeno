use conformance::{CaseError, Conformance, Outcome};
use muster_core::canvas::{
    self, CanvasDocument, CanvasDocumentKind, CanvasImageType, CanvasPolicyMode,
};
use serde_json::{Value, json};

#[test]
fn canvas_conformance() {
    let corpus = Conformance::load("canvas.json");
    assert_eq!(corpus.run(render_case), corpus.cases.len());
}

fn render_case(given: &Value) -> Outcome {
    let kind = match given["kind"].as_str() {
        Some("markdown") => CanvasDocumentKind::Markdown,
        Some("html") => CanvasDocumentKind::Html,
        Some("png") => CanvasDocumentKind::Image(CanvasImageType::Png),
        Some("svg") => CanvasDocumentKind::Image(CanvasImageType::Svg),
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
    let page = match canvas::render(&CanvasDocument { kind, bytes, title }, mode) {
        Ok(page) => page,
        Err(error) => return Ok(json!({ "invalid_utf8_at": error.valid_up_to() })),
    };
    let html = if kind == CanvasDocumentKind::Html {
        page.html
    } else {
        let (before, _, after) = split_stylesheet(&page.html)?;
        format!("{before}<style></style>{after}")
    };
    Ok(json!({
        "html": html,
        "policy": {
            "load_schemes": page.policy.load_schemes,
            "external_link_schemes": page.policy.external_link_schemes,
            "scripts_enabled": page.policy.scripts_enabled
        }
    }))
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
            style.contains(&format!("var(--muster-{variable},")),
            "missing fallback for {variable}"
        );
    }

    let image = canvas::render(
        &CanvasDocument {
            kind: CanvasDocumentKind::Image(CanvasImageType::Svg),
            bytes: b"<svg/>".to_vec(),
            title: String::new(),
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
    // about a second for 32 KiB, so minutes for this, and hours at the 4 MiB document limit.
    let page = "<1<!<-".repeat(512 * 1024 / 6);
    let started = std::time::Instant::now();
    assert_eq!(canvas::remote_page_resources(&page), Vec::<&str>::new());
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
}
