//! How an intent's canvas document is written as JSON, for a daemon's journal and for a plugin
//! test: text as it is, and an image, whose bytes no JSON string holds, as base64.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeno_core::canvas::{CanvasDocument, CanvasDocumentKind, CanvasImageType};

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Written {
    Markdown {
        body: String,
    },
    Html {
        body: String,
    },
    Url {
        url: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        daemon: String,
    },
    Image {
        image_type: String,
        body_base64: String,
    },
}

#[derive(Serialize, Deserialize)]
struct Titled {
    #[serde(flatten)]
    content: Written,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    title: String,
}

pub(crate) fn serialize<S: Serializer>(
    document: &CanvasDocument,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let text = || String::from_utf8(document.bytes.clone()).map_err(serde::ser::Error::custom);
    let content = match document.kind {
        CanvasDocumentKind::Markdown => Written::Markdown { body: text()? },
        CanvasDocumentKind::Html => Written::Html { body: text()? },
        CanvasDocumentKind::Url => Written::Url { url: text()?, daemon: document.daemon.clone() },
        CanvasDocumentKind::Image(image) => Written::Image {
            image_type: image.media_type().to_string(),
            body_base64: STANDARD.encode(&document.bytes),
        },
    };
    Titled { content, title: document.title.clone() }.serialize(serializer)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<CanvasDocument, D::Error> {
    let Titled { content, title } = Titled::deserialize(deserializer)?;
    let mut named = String::new();
    let (kind, bytes) = match content {
        Written::Markdown { body } => (CanvasDocumentKind::Markdown, body.into_bytes()),
        Written::Html { body } => (CanvasDocumentKind::Html, body.into_bytes()),
        Written::Url { url, daemon } => {
            named = daemon;
            (CanvasDocumentKind::Url, url.into_bytes())
        }
        Written::Image { image_type, body_base64 } => {
            let image = CanvasImageType::from_media_type(&image_type).ok_or_else(|| {
                serde::de::Error::custom(format!("`{image_type}` is not a canvas image type"))
            })?;
            let bytes = STANDARD.decode(body_base64).map_err(serde::de::Error::custom)?;
            (CanvasDocumentKind::Image(image), bytes)
        }
    };
    Ok(CanvasDocument { kind, bytes, title, daemon: named })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Guards, Intent};

    fn writing(kind: CanvasDocumentKind, bytes: &[u8]) -> Intent {
        Intent::CanvasWrite {
            pane: "p1".into(),
            document: CanvasDocument {
                kind,
                bytes: bytes.to_vec(),
                title: "T".into(),
                daemon: if kind == CanvasDocumentKind::Url { "d2" } else { "" }.into(),
            },
            guards: Guards::default(),
        }
    }

    #[test]
    fn every_kind_of_document_reads_back_as_it_was_kept() {
        let png = CanvasDocumentKind::Image(CanvasImageType::Png);
        for intent in [
            writing(CanvasDocumentKind::Markdown, b"# Hi"),
            writing(CanvasDocumentKind::Html, b"<p>"),
            writing(CanvasDocumentKind::Url, b"https://example.com/"),
            writing(png, b"\x89PNG\r\n\x1a\n\xff\0"),
        ] {
            let kept = serde_json::to_string(&intent).unwrap();
            assert_eq!(serde_json::from_str::<Intent>(&kept).unwrap(), intent, "{kept}");
            let mut shed = intent;
            shed.shed();
            let kept = serde_json::to_string(&shed).unwrap();
            assert_eq!(serde_json::from_str::<Intent>(&kept).unwrap(), shed, "{kept}");
        }
    }

    #[test]
    fn a_text_document_kept_by_an_older_daemon_still_reads() {
        let kept = r##"{"intent":"canvas_write","pane":"p1","document":{"kind":"markdown","body":"# Hi"}}"##;
        let Intent::CanvasWrite { document, .. } = serde_json::from_str(kept).unwrap() else {
            panic!("not a canvas write");
        };
        assert_eq!(document.kind, CanvasDocumentKind::Markdown);
        assert_eq!((document.bytes.as_slice(), document.title.as_str()), (&b"# Hi"[..], ""));
    }
}
