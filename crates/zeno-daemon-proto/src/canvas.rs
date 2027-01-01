use zeno_core::canvas::{
    CanvasDocument, CanvasDocumentKind, CanvasKind, ScriptError, ScriptErrorKind, ScriptErrors,
};

use crate::canvas_script_error::Kind as WireErrorKind;
use crate::{
    CanvasDocument as WireDocument, CanvasKind as WireKind, CanvasScriptError as WireError,
    CanvasScriptErrors as WireErrors,
};

pub fn kind(kind: WireKind) -> CanvasKind {
    match kind {
        WireKind::Unspecified => CanvasKind::Unknown,
        WireKind::Markdown => CanvasKind::Markdown,
        WireKind::Html => CanvasKind::Html,
        WireKind::Image => CanvasKind::Image,
        WireKind::Url => CanvasKind::Url,
    }
}

pub fn encode(document: CanvasDocument) -> WireDocument {
    let CanvasDocument { kind, bytes, title, daemon } = document;
    let (kind, image_type) = match kind {
        CanvasDocumentKind::Markdown => (WireKind::Markdown, ""),
        CanvasDocumentKind::Html => (WireKind::Html, ""),
        CanvasDocumentKind::Image(image) => (WireKind::Image, image.media_type()),
        CanvasDocumentKind::Url => (WireKind::Url, ""),
    };
    WireDocument { kind: kind.into(), body: bytes, image_type: image_type.into(), title, daemon }
}

pub fn decode(document: WireDocument) -> Result<CanvasDocument, String> {
    CanvasDocument::from_parts(
        kind(document.kind()),
        document.body,
        document.title,
        &document.image_type,
        document.daemon,
    )
}

pub fn encode_script_errors(errors: ScriptErrors) -> WireErrors {
    let errors = errors.held();
    WireErrors {
        errors: errors
            .errors
            .into_iter()
            .map(|error| WireError {
                kind: match error.kind {
                    ScriptErrorKind::Parse => WireErrorKind::Parse,
                    ScriptErrorKind::Exception => WireErrorKind::Exception,
                    ScriptErrorKind::Rejection => WireErrorKind::Rejection,
                    ScriptErrorKind::Load => WireErrorKind::Load,
                }
                .into(),
                message: error.message,
                line: error.line,
                column: error.column,
                source: error.source,
            })
            .collect(),
        truncated: errors.truncated,
    }
}

/// What `errors` says, within what is kept of a page's. An error of a kind this build does not
/// know is left out.
pub fn decode_script_errors(errors: WireErrors) -> ScriptErrors {
    let known = errors
        .errors
        .into_iter()
        .filter_map(|error| {
            let kind = match error.kind() {
                WireErrorKind::Unspecified => return None,
                WireErrorKind::Parse => ScriptErrorKind::Parse,
                WireErrorKind::Exception => ScriptErrorKind::Exception,
                WireErrorKind::Rejection => ScriptErrorKind::Rejection,
                WireErrorKind::Load => ScriptErrorKind::Load,
            };
            Some(ScriptError {
                kind,
                message: error.message,
                line: error.line,
                column: error.column,
                source: error.source,
            })
        })
        .collect();
    ScriptErrors { errors: known, truncated: errors.truncated }.held()
}
