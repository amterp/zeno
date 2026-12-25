//! Native overlays a plugin, a CLI publisher or an API client puts next to a control or inside a
//! window or pane (`ui.overlay`, `zeno ui overlay`, `Ui.PutOverlay`).
//!
//! Every producer turns what it was handed into a [`Draft`] and calls [`validate`], so Lua, the
//! CLI, the API and the daemon wire cannot disagree about what a valid overlay is. The publishing
//! daemon keeps accepted overlays in a [`Ledger`], which owns keys, generations, publisher epochs,
//! response handles and the rule that an interactive card holds its key until it ends. What a
//! publisher hears back is a [`Notice`], whose fields keep one shape for Lua, JSON lines and the
//! API.
//!
//! [`RUNTIME`] says which [`Feature`]s this build serves. A spec that needs a feature outside
//! the set it is checked against is refused as a whole, never drawn in part.

mod board;
mod card_id;
mod features;
mod feedback;
mod layout;
mod ledger;
mod observe;
mod spec;
mod validate;

pub use board::{
    Absence, Applied, Board, CardView, Projection, Publication, Publisher, TargetRef, Whereabouts,
    layer_of,
};
pub use card_id::CardId;
pub use features::{Feature, Features, Phase, PreviewOffer, RUNTIME};
pub use feedback::{
    Delivery, EndReason, Feedback, FieldValue, Notice, Origin, Receipt, Signal, SuspendReason,
};
pub use layout::{
    ARROW_CORNER_PT, CardPlacement, CardRequest, FOLD_HEIGHT_PT, FOLD_MIN_WIDTH_PT, Fallback, Fold,
    Geometry, Layer, Layout, MIN_TARGET_PT, Placer, Point, Presentation, Rect, Reserved,
    SPOTLIGHT_OUTSET_PT, Size, Spotlight, TargetGeometry, Visibility, WINDOW_TARGET, stack_name,
};
pub use ledger::{
    Accepted, Acknowledged, Dismissed, Ended, Handle, Identity, Ledger, MAX_ANSWER_ID_BYTES,
    MAX_RESPONSES_PER_GENERATION, MAX_SUBMISSIONS_PER_GENERATION, Owner, Responded, Submission,
};
pub use observe::{Credit, Gesture, Invocation, MAX_PENDING_GESTURES, Observer, Outcome};
pub use spec::{
    Anchor, Body, Button, Card, Choice, Composer, Draft, DraftAnchor, DraftBody, DraftButton,
    DraftCard, DraftChoice, DraftComposer, DraftLinkPreview, Effect, Emphasis, LinkPreview,
    MessageRef, OverlaySpec, PaneRef, Placement, Position, PreviewLoad, Role, Side, Target, Tone,
};
pub use validate::{
    Context, DEFAULT_GAP_PT, DEFAULT_SUBMIT_LABEL, Limits, MAX_ACTIONS, MAX_CHOICES, MAX_GAP_PT,
    MAX_ID_BYTES, MAX_INSET_PT, MAX_KEY_BYTES, MAX_LABEL_CHARS, MAX_PLACEHOLDER_CHARS,
    MAX_REF_BYTES, MAX_SHORTCUT_BYTES, MAX_STATUS_CHARS, MAX_TITLE_CHARS, MAX_TTL_MS, Rejection,
    RejectionCode, Scope, granted_emphasis, require_features, validate, validate_key,
    validate_link_preview, validate_loaded_card,
};
