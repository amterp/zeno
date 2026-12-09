use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use muster_core::canvas::{CanvasImageType, MAX_BODY, remote_page_resources};
use muster_core::names::{Mint, Minter};
use muster_proto::{CanvasDocument, CanvasKind, Request, request};

use crate::Trouble;
use crate::args::TextSource;

pub(crate) fn load(
    request: &mut Request,
    from: &TextSource,
    input: &mut impl Read,
) -> Result<(), Trouble> {
    let document = match request.payload.as_mut() {
        Some(request::Payload::OpenCanvas(open)) => open.document.as_mut(),
        Some(request::Payload::WriteCanvas(write)) => write.document.as_mut(),
        _ => None,
    }
    .expect("canvas input requires a document");
    let mut body = Vec::new();
    let limit = (MAX_BODY + 1) as u64;
    let read = match from {
        TextSource::File(path) => {
            std::fs::File::open(path).and_then(|file| file.take(limit).read_to_end(&mut body))
        }
        TextSource::Stdin => input.take(limit).read_to_end(&mut body),
    };
    read.map_err(|error| {
        Trouble::Refused(format!("could not read {} ({error})", from.described()))
    })?;
    if body.len() > MAX_BODY {
        return Err(Trouble::Refused("a canvas document is at most 4 MiB".into()));
    }
    if document.kind() == CanvasKind::Image {
        let kind = CanvasImageType::detect(&body).ok_or_else(|| {
            Trouble::Refused(format!(
                "{} is not a PNG, JPEG, GIF, WebP or SVG image",
                from.described(),
            ))
        })?;
        document.image_type = kind.media_type().to_string();
    } else if std::str::from_utf8(&body).is_err() {
        return Err(Trouble::Refused(format!("{} is not UTF-8 text", from.described())));
    }
    document.body = body;
    Ok(())
}

/// What to tell the author of an HTML document that links scripts or stylesheets from the
/// network, which a canvas never loads, so the page they see is not blank without a reason.
pub(crate) fn remote_resources_note(request: &Request) -> Option<String> {
    let document = match request.payload.as_ref()? {
        request::Payload::OpenCanvas(open) => open.document.as_ref(),
        request::Payload::WriteCanvas(write) => write.document.as_ref(),
        _ => None,
    }?;
    if document.kind() != CanvasKind::Html {
        return None;
    }
    let remote = remote_page_resources(std::str::from_utf8(&document.body).ok()?);
    let (first, rest) = remote.split_first()?;
    let more = if rest.is_empty() { String::new() } else { format!(" and {} more", rest.len()) };
    // The URL is the document's text, so escaping keeps its control characters off the terminal.
    let first = first.escape_debug();
    Some(format!(
        "this page loads {first}{more} from the network, which a canvas blocks; \
         put its scripts and stylesheets in the document instead"
    ))
}

pub(crate) fn write_original(
    document: &CanvasDocument,
    stdout_is_terminal: bool,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    if stdout_is_terminal && document.kind() == CanvasKind::Image {
        return Err(Trouble::Refused(
            "read an image with --output FILE, redirect stdout, or use --json for its metadata"
                .into(),
        ));
    }
    out.write_all(&document.body)
        .and_then(|()| out.flush())
        .map_err(|error| Trouble::Refused(format!("could not print the canvas document ({error})")))
}

pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), Trouble> {
    let fail = |error| {
        Trouble::Refused(format!("could not write the canvas to {} ({error})", path.display()))
    };
    let temporary = path.with_file_name(format!(".muster-{}.tmp", Minter::new(Mint::Drawn).pane()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(fail)?;
    let written = file.write_all(bytes).and_then(|()| file.flush());
    drop(file);
    if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, path)) {
        let _ = std::fs::remove_file(temporary);
        return Err(fail(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_input_stops_after_one_byte_past_the_document_limit() {
        let mut input = std::io::Cursor::new(vec![b' '; MAX_BODY + 20]);
        let mut request = Request::new(request::Payload::WriteCanvas(muster_proto::WriteCanvas {
            document: Some(CanvasDocument {
                kind: CanvasKind::Markdown.into(),
                ..CanvasDocument::default()
            }),
            ..muster_proto::WriteCanvas::default()
        }));
        let refusal = load(&mut request, &TextSource::Stdin, &mut input).unwrap_err();
        assert!(refusal.detail().contains("4 MiB"));
        assert_eq!(input.position(), (MAX_BODY + 1) as u64);
    }

    #[test]
    fn canvas_image_read_refuses_a_terminal_before_writing_bytes() {
        let document = CanvasDocument {
            kind: CanvasKind::Image.into(),
            body: vec![0xff],
            ..CanvasDocument::default()
        };
        let mut out = Vec::new();
        let refusal = write_original(&document, true, &mut out).unwrap_err();
        assert!(refusal.detail().contains("--output FILE"));
        assert!(out.is_empty());
    }

    fn html_write(body: &str) -> Request {
        Request::new(request::Payload::WriteCanvas(muster_proto::WriteCanvas {
            document: Some(CanvasDocument {
                kind: CanvasKind::Html.into(),
                body: body.as_bytes().to_vec(),
                ..CanvasDocument::default()
            }),
            ..muster_proto::WriteCanvas::default()
        }))
    }

    #[test]
    fn remote_resources_note_names_the_first_url_and_counts_the_rest() {
        let one = html_write(r#"<script src="https://cdn.example/a.js"></script>"#);
        assert_eq!(
            remote_resources_note(&one).as_deref(),
            Some(
                "this page loads https://cdn.example/a.js from the network, which a canvas \
                 blocks; put its scripts and stylesheets in the document instead"
            ),
        );
        let three = html_write(concat!(
            r#"<script src="https://cdn.example/a.js"></script>"#,
            r#"<script src="https://cdn.example/b.js"></script>"#,
            r#"<link rel="stylesheet" href="https://cdn.example/c.css">"#,
        ));
        assert!(
            remote_resources_note(&three)
                .unwrap()
                .starts_with("this page loads https://cdn.example/a.js and 2 more from")
        );
    }

    #[test]
    fn remote_resources_note_escapes_control_characters_in_the_url() {
        let request = html_write("<script src=\"https://cdn.example/\x1b[2J\n.js\"></script>");
        let note = remote_resources_note(&request).unwrap();
        assert!(
            note.starts_with(r"this page loads https://cdn.example/\u{1b}[2J\n.js from"),
            "{note}"
        );
    }

    #[test]
    fn remote_resources_note_is_only_for_an_html_page_that_links_the_network() {
        assert_eq!(remote_resources_note(&html_write("<script>1</script>")), None);
        let mut markdown = html_write(r#"<script src="https://cdn.example/a.js"></script>"#);
        let Some(request::Payload::WriteCanvas(write)) = markdown.payload.as_mut() else {
            unreachable!()
        };
        write.document.as_mut().unwrap().kind = CanvasKind::Markdown.into();
        assert_eq!(remote_resources_note(&markdown), None);
    }
}
