//! The terminal Zeno reasons with rather than shows.
//!
//! libghostty-vt: the same engine the renderer runs, headless. The input path encodes keys
//! with it and tests read grids from it. Nothing here needs a GPU, a window, or a running
//! app.

mod build_info;
mod cells;
mod compression;
mod effects;
mod ffi;
mod formatter;
mod grid;
mod key_encoder;
mod key_mapping;
mod modes;
mod mouse_encoder;
mod paste;
mod replay;
pub mod search;
mod state;
mod terminal;
mod width;

pub use build_info::engine_version;
pub use compression::{CompressionStep, MemoryUsage, ScreenMemory};
pub use effects::{
    Answers, ClipboardContent, ClipboardLocation, ColorScheme, Effect, ProgramStatus,
    ProgramStatusKind, ProgramStatusState, Progress, ShellStep,
};
pub use formatter::{
    Extras, Format, FormatOptions, Rows, ScreenExtras, ScreenFormatOptions, Selection,
};
pub use grid::{Cell, Color, Cursor, Grid, Row, Style, Width};
pub use key_encoder::{
    EncoderError, KeyEncoder, KeyModes, RawKeyEvent, key_code, key_of, kitty_flags,
};
pub use modes::Mode;
pub use mouse_encoder::{MouseAction, MouseButton, MouseEncoder, MouseEvent, MouseGeometry};
pub use paste::{encode_paste, paste_is_safe};
pub use state::{CursorShape, Palette, Rgb, Screen};
pub use terminal::{Terminal, TerminalError, TerminalOptions};
pub use width::clusters;
