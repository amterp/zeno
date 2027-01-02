//! Headless state and motion engine for keyboard copy mode.
//!
//! Tracks cursor and selection in monotonic history coordinates (`rows_trimmed + screen_row`)
//! so live output and scrollback pruning never shift what is selected. Row text is supplied on
//! demand by the caller, keeping this module free of OS and renderer types.

use crate::input::{Key, KeyAction, KeyEvent, Modifiers};

const MAX_WORD_SCAN_ROWS: usize = 64;

/// A row past the end of any screen, which a terminal takes as the live bottom. Output can arrive
/// between reading the grid and scrolling, and a terminal sent to the row that was the bottom
/// would then stop just short of it and never follow its output again.
const LIVE_BOTTOM: u64 = u32::MAX as u64;

/// Active-screen geometry and scrollback counters read from a surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridInfo {
    pub cols: u16,
    pub rows: u16,
    pub total_rows: u64,
    pub viewport_top_row: u64,
    pub rows_trimmed: u64,
    pub cursor_col: u16,
    pub cursor_row: u64,
    pub is_alternate_screen: bool,
}

impl GridInfo {
    fn max_row(self) -> u64 {
        self.total_rows.saturating_sub(1)
    }
    fn max_col(self) -> u16 {
        self.cols.saturating_sub(1)
    }
    fn max_vp(self) -> u64 {
        self.total_rows.saturating_sub(u64::from(self.rows))
    }
    fn scroll_target(self, row: u64) -> u64 {
        if row >= self.max_vp() { LIVE_BOTTOM } else { row }
    }
    fn to_abs(self, screen_row: u64) -> u64 {
        self.rows_trimmed.saturating_add(screen_row)
    }
    fn to_screen(self, abs_row: u64) -> u64 {
        abs_row.saturating_sub(self.rows_trimmed).min(self.max_row())
    }
}

/// Cell bit flags matching `ghostty_copy_cell_flags_e`.
pub const CELL_HAS_TEXT: u8 = 1 << 0;
pub const CELL_WIDE: u8 = 1 << 1;
pub const CELL_SPACER_TAIL: u8 = 1 << 2;
pub const CELL_SPACER_HEAD: u8 = 1 << 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellInfo {
    pub codepoint: u32,
    pub flags: u8,
}

impl CellInfo {
    pub fn has_text(self) -> bool {
        (self.flags & CELL_HAS_TEXT) != 0
    }
    pub fn is_wide(self) -> bool {
        (self.flags & CELL_WIDE) != 0
    }
    pub fn is_spacer_tail(self) -> bool {
        (self.flags & CELL_SPACER_TAIL) != 0
    }

    fn class(self) -> CharClass {
        if self.is_spacer_tail() || !self.has_text() || self.codepoint == 0 {
            return CharClass::Blank;
        }
        match char::from_u32(self.codepoint) {
            Some(c) if !c.is_whitespace() => {
                if c.is_alphanumeric() || c == '_' {
                    CharClass::Word
                } else {
                    CharClass::Punct
                }
            }
            _ => CharClass::Blank,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Blank,
    Word,
    Punct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionKind {
    #[default]
    None,
    Char,
    Line,
    Block,
}

impl SelectionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "COPY",
            Self::Char => "VISUAL",
            Self::Line => "LINE",
            Self::Block => "BLOCK",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopySelection {
    pub start_row: u64,
    pub start_col: u16,
    pub end_row: u64,
    pub end_col: u16,
    pub rectangle: bool,
}

impl CopySelection {
    fn new(start_row: u64, start_col: u16, end_row: u64, end_col: u16, rectangle: bool) -> Self {
        Self { start_row, start_col, end_row, end_col, rectangle }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyCommand {
    Exit,
    Left,
    Down,
    Up,
    Right,
    WordForward,
    WordBackward,
    WordEnd,
    LineStart,
    LineFirstNonBlank,
    LineEnd,
    HalfPageUp,
    HalfPageDown,
    PageUp,
    PageDown,
    Top,
    Bottom,
    SelectChar,
    SelectLine,
    SelectBlock,
    SwapEnds,
    Copy,
    Search,
}

/// Maps key events to copy-mode commands (kept separate so `[copy_mode.keymap]` can override it).
#[derive(Debug, Clone, Default)]
pub struct CopyKeymap;

impl CopyKeymap {
    pub fn resolve(&self, key: &KeyEvent) -> Option<CopyCommand> {
        use CopyCommand as C;
        if key.action == KeyAction::Release || key.is_composing {
            return None;
        }
        let held = key.modifiers.intersection(Modifiers::CHORD);
        if held == Modifiers::CONTROL {
            return match key.key {
                Key::KeyC => Some(C::Exit),
                Key::KeyU => Some(C::HalfPageUp),
                Key::KeyD => Some(C::HalfPageDown),
                Key::KeyB => Some(C::PageUp),
                Key::KeyF => Some(C::PageDown),
                Key::KeyV => Some(C::SelectBlock),
                _ => None,
            };
        }
        if held == Modifiers::NONE {
            let special = match key.key {
                Key::Escape => Some(C::Exit),
                Key::ArrowLeft => Some(C::Left),
                Key::ArrowDown => Some(C::Down),
                Key::ArrowUp => Some(C::Up),
                Key::ArrowRight => Some(C::Right),
                Key::Home => Some(C::LineStart),
                Key::End => Some(C::LineEnd),
                Key::PageUp => Some(C::PageUp),
                Key::PageDown => Some(C::PageDown),
                Key::Enter | Key::NumpadEnter => Some(C::Copy),
                Key::Space => Some(C::SelectChar),
                _ => None,
            };
            if special.is_some() {
                return special;
            }
        }
        if held == Modifiers::NONE || held == Modifiers::SHIFT {
            return match key.text.as_str() {
                "h" => Some(C::Left),
                "j" => Some(C::Down),
                "k" => Some(C::Up),
                "l" => Some(C::Right),
                "w" => Some(C::WordForward),
                "b" => Some(C::WordBackward),
                "e" => Some(C::WordEnd),
                "0" => Some(C::LineStart),
                "^" => Some(C::LineFirstNonBlank),
                "$" => Some(C::LineEnd),
                "g" => Some(C::Top),
                "G" => Some(C::Bottom),
                "v" => Some(C::SelectChar),
                "V" => Some(C::SelectLine),
                "o" => Some(C::SwapEnds),
                "y" => Some(C::Copy),
                "q" => Some(C::Exit),
                "/" => Some(C::Search),
                _ => None,
            };
        }
        None
    }
}

/// Rendered state and side effects the shell applies after one copy-mode step.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyEffect {
    pub active: bool,
    pub cursor_screen_row: u64,
    pub cursor_col: u16,
    pub cursor_wide: bool,
    pub viewport_top_row: u64,
    pub total_rows: u64,
    pub mode_label: &'static str,
    pub selection: Option<CopySelection>,
    pub clear_selection: bool,
    pub scroll_to_row: Option<u64>,
    pub copy_selection: bool,
    pub open_find: bool,
}

/// Result of feeding a key or row to [`CopyMode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyStep {
    NeedRow(u64),
    Done(CopyEffect),
}

#[derive(Debug, Clone, Copy)]
enum PendingScan {
    AlignWide { moved_right: bool, scroll_to: Option<u64> },
    LineEdge(CopyCommand),
    WordForward { start_class: Option<CharClass>, remaining: usize, col: Option<usize> },
    WordBackward { remaining: usize, col: Option<usize> },
    WordEnd { remaining: usize, col: Option<usize>, stepped: bool },
}

#[derive(Debug, Clone)]
pub struct CopyMode {
    cursor_abs_row: u64,
    cursor_col: u16,
    cursor_wide: bool,
    cols: u16,
    anchor: Option<(u64, u16)>,
    selection_kind: SelectionKind,
    is_alternate_screen: bool,
    /// The grid as the last step left it, which says whether output has moved the view since.
    seen: GridInfo,
    /// The view's top row when copy mode last kept it from following output.
    held_abs_row: Option<u64>,
    /// Whether the primary screen's view was held by copy mode when a program switched to the
    /// alternate screen.
    held_primary_view: bool,
    pending: Option<PendingScan>,
    keymap: CopyKeymap,
}

impl CopyMode {
    pub fn enter(grid: GridInfo) -> (Self, CopyEffect) {
        let (row, col) = initial_cursor(grid);
        let state = Self {
            cursor_abs_row: grid.to_abs(row),
            cursor_col: col,
            cursor_wide: false,
            cols: grid.cols,
            anchor: None,
            selection_kind: SelectionKind::None,
            is_alternate_screen: grid.is_alternate_screen,
            seen: grid,
            held_abs_row: None,
            held_primary_view: false,
            pending: None,
            keymap: CopyKeymap,
        };
        let effect = state.effect(grid, None, false);
        (state, effect)
    }

    pub fn sync(&mut self, grid: GridInfo, clamp_to_viewport: bool) -> CopyEffect {
        self.keep_hold_through_resize(grid);
        let cleared = self.reconcile_screen(grid);
        if clamp_to_viewport && grid.rows > 0 {
            let vp_top = grid.viewport_top_row.min(grid.max_vp());
            let vp_end =
                vp_top.saturating_add(u64::from(grid.rows.saturating_sub(1))).min(grid.max_row());
            let row = grid.to_screen(self.cursor_abs_row).clamp(vp_top, vp_end);
            self.cursor_abs_row = grid.to_abs(row);
        }
        self.cursor_col = self.cursor_col.min(grid.max_col());
        let held = if clamp_to_viewport { None } else { self.hold_view(grid) };
        let mut eff = self.effect(grid, held, self.cursor_wide);
        eff.clear_selection = cleared && eff.selection.is_none();
        self.saw(grid, &eff);
        eff
    }

    fn hold_view(&mut self, grid: GridInfo) -> Option<u64> {
        let held = self.view_before_output(grid);
        self.held_abs_row = held.map(|row| grid.to_abs(row)).or(self.held_abs_row);
        held
    }

    /// A resize wraps lines anew and so numbers the rows anew, while the view stays on its text.
    fn keep_hold_through_resize(&mut self, grid: GridInfo) {
        let was = self.seen;
        let resized = (was.cols, was.rows) != (grid.cols, grid.rows)
            && was.is_alternate_screen == grid.is_alternate_screen;
        if resized && self.held_abs_row == Some(was.to_abs(was.viewport_top_row)) {
            self.held_abs_row = Some(grid.to_abs(grid.viewport_top_row));
        }
    }

    /// The row to put the view back on when it sat at the live bottom and new output took it
    /// along. A terminal stops following once it is scrolled off the bottom, so this happens
    /// once for each stay there.
    fn view_before_output(&self, grid: GridInfo) -> Option<u64> {
        let was = self.seen;
        let end = |grid: GridInfo| grid.to_abs(grid.total_rows);
        let same_screen = (was.cols, was.rows, was.is_alternate_screen)
            == (grid.cols, grid.rows, grid.is_alternate_screen);
        let followed = was.viewport_top_row >= was.max_vp()
            && grid.viewport_top_row >= grid.max_vp()
            && end(grid) > end(was);
        (same_screen && followed).then(|| grid.to_screen(was.to_abs(was.viewport_top_row)))
    }

    fn saw(&mut self, grid: GridInfo, effect: &CopyEffect) {
        self.seen = GridInfo { viewport_top_row: effect.viewport_top_row, ..grid };
    }

    pub fn handle_key(&mut self, key: &KeyEvent, grid: GridInfo) -> CopyStep {
        self.step_in_held_view(grid, |mode, grid| mode.key_step(key, grid))
    }

    pub fn supply_row(&mut self, screen_row: u64, cells: &[CellInfo], grid: GridInfo) -> CopyStep {
        self.step_in_held_view(grid, |mode, grid| mode.row_step(screen_row, cells, grid))
    }

    /// Takes a step from the view the person was looking at, since a key can come before the
    /// sync that would have put it back.
    fn step_in_held_view(
        &mut self,
        grid: GridInfo,
        step: impl FnOnce(&mut Self, GridInfo) -> CopyStep,
    ) -> CopyStep {
        self.keep_hold_through_resize(grid);
        let held = self.hold_view(grid);
        let viewed = GridInfo { viewport_top_row: held.unwrap_or(grid.viewport_top_row), ..grid };
        let mut outcome = step(self, viewed);
        if let CopyStep::Done(effect) = &mut outcome {
            effect.scroll_to_row = effect.scroll_to_row.or(held);
            self.saw(grid, effect);
        }
        outcome
    }

    fn key_step(&mut self, key: &KeyEvent, grid: GridInfo) -> CopyStep {
        self.pending = None;
        let cleared = self.reconcile_screen(grid);
        let Some(cmd) = self.keymap.resolve(key) else {
            let mut eff = self.effect(grid, None, self.cursor_wide);
            eff.clear_selection = cleared && eff.selection.is_none();
            return CopyStep::Done(eff);
        };
        self.run_command(cmd, grid, cleared)
    }

    fn row_step(&mut self, screen_row: u64, cells: &[CellInfo], grid: GridInfo) -> CopyStep {
        let Some(scan) = self.pending.take() else {
            return CopyStep::Done(self.effect(grid, None, self.cursor_wide));
        };
        match scan {
            PendingScan::AlignWide { moved_right, scroll_to } => {
                let mut col = usize::from(self.cursor_col);
                if cells.get(col).is_some_and(|c| c.is_spacer_tail()) {
                    col = if moved_right && col + 1 < cells.len() {
                        col + 1
                    } else {
                        col.saturating_sub(1)
                    };
                }
                self.land(screen_row, col, cells, grid, scroll_to)
            }
            PendingScan::LineEdge(cmd) => {
                let col = match cmd {
                    CopyCommand::LineFirstNonBlank => first_non_blank(cells).unwrap_or(0),
                    CopyCommand::LineEnd => last_non_blank(cells).unwrap_or(0),
                    _ => 0,
                };
                self.land(screen_row, col, cells, grid, None)
            }
            PendingScan::WordForward { start_class, remaining, col } => {
                self.step_word_forward(screen_row, cells, grid, start_class, remaining, col)
            }
            PendingScan::WordBackward { remaining, col } => {
                self.step_word_backward(screen_row, cells, grid, remaining, col)
            }
            PendingScan::WordEnd { remaining, col, stepped } => {
                self.step_word_end(screen_row, cells, grid, remaining, col, stepped)
            }
        }
    }

    fn run_command(&mut self, cmd: CopyCommand, grid: GridInfo, cleared: bool) -> CopyStep {
        use CopyCommand as C;
        let cur_row = grid.to_screen(self.cursor_abs_row);
        let max_row = grid.max_row();
        let max_col = grid.max_col();

        match cmd {
            C::Exit => CopyStep::Done(self.exit_effect(grid, false)),
            C::Copy if self.selection_kind != SelectionKind::None => {
                CopyStep::Done(self.exit_effect(grid, true))
            }
            C::Copy | C::Search => {
                let mut eff = self.effect(grid, None, self.cursor_wide);
                eff.clear_selection = cleared && eff.selection.is_none();
                eff.open_find = cmd == C::Search;
                CopyStep::Done(eff)
            }
            C::SelectChar => self.toggle_selection(SelectionKind::Char, grid),
            C::SelectLine => self.toggle_selection(SelectionKind::Line, grid),
            C::SelectBlock => self.toggle_selection(SelectionKind::Block, grid),
            C::SwapEnds => {
                if let Some((a_abs, a_col)) = self.anchor {
                    let prev = (self.cursor_abs_row, self.cursor_col);
                    self.cursor_abs_row = a_abs;
                    self.cursor_col = a_col.min(max_col);
                    self.anchor = Some(prev);
                    return self.need_align(grid.to_screen(self.cursor_abs_row), false, None);
                }
                CopyStep::Done(self.finish_motion(grid, None, self.cursor_wide))
            }
            C::Left | C::Right => {
                let right = cmd == C::Right;
                self.cursor_col = if right {
                    (self.cursor_col + 1).min(max_col)
                } else {
                    self.cursor_col.saturating_sub(1)
                };
                self.need_align(cur_row, right, None)
            }
            C::Up | C::Down => {
                let next = if cmd == C::Up {
                    cur_row.saturating_sub(1)
                } else {
                    cur_row.saturating_add(1).min(max_row)
                };
                self.cursor_abs_row = grid.to_abs(next);
                self.need_align(next, false, None)
            }
            C::LineStart => {
                self.cursor_col = 0;
                self.cursor_wide = false;
                CopyStep::Done(self.finish_motion(grid, None, false))
            }
            C::LineFirstNonBlank | C::LineEnd => {
                self.pending = Some(PendingScan::LineEdge(cmd));
                CopyStep::NeedRow(cur_row)
            }
            C::Top => {
                self.cursor_abs_row = grid.to_abs(0);
                self.cursor_col = 0;
                self.cursor_wide = false;
                CopyStep::Done(self.finish_motion(grid, Some(0), false))
            }
            C::Bottom => {
                self.cursor_abs_row = grid.to_abs(max_row);
                self.need_align(max_row, false, Some(grid.max_vp()))
            }
            C::HalfPageUp | C::HalfPageDown | C::PageUp | C::PageDown => {
                let half = matches!(cmd, C::HalfPageUp | C::HalfPageDown);
                let step = i64::from((if half { grid.rows / 2 } else { grid.rows }).max(1));
                let delta = if matches!(cmd, C::HalfPageUp | C::PageUp) { -step } else { step };
                let next_vp = apply_delta(grid.viewport_top_row, delta, grid.max_vp());
                let vp_end =
                    next_vp.saturating_add(u64::from(grid.rows.saturating_sub(1))).min(max_row);
                let next_row = apply_delta(cur_row, delta, max_row).clamp(next_vp, vp_end);
                self.cursor_abs_row = grid.to_abs(next_row);
                self.need_align(next_row, false, Some(next_vp))
            }
            C::WordForward => {
                self.pending = Some(PendingScan::WordForward {
                    start_class: None,
                    remaining: MAX_WORD_SCAN_ROWS,
                    col: Some(usize::from(self.cursor_col)),
                });
                CopyStep::NeedRow(cur_row)
            }
            C::WordBackward => {
                self.pending = Some(PendingScan::WordBackward {
                    remaining: MAX_WORD_SCAN_ROWS,
                    col: Some(usize::from(self.cursor_col)),
                });
                CopyStep::NeedRow(cur_row)
            }
            C::WordEnd => {
                self.pending = Some(PendingScan::WordEnd {
                    remaining: MAX_WORD_SCAN_ROWS,
                    col: Some(usize::from(self.cursor_col)),
                    stepped: false,
                });
                CopyStep::NeedRow(cur_row)
            }
        }
    }

    fn need_align(&mut self, row: u64, moved_right: bool, scroll_to: Option<u64>) -> CopyStep {
        self.pending = Some(PendingScan::AlignWide { moved_right, scroll_to });
        CopyStep::NeedRow(row)
    }

    fn land(
        &mut self,
        row: u64,
        col: usize,
        cells: &[CellInfo],
        grid: GridInfo,
        scroll_to: Option<u64>,
    ) -> CopyStep {
        self.cursor_abs_row = grid.to_abs(row);
        self.cursor_col = u16::try_from(col).unwrap_or(u16::MAX).min(grid.max_col());
        self.cursor_wide = cells.get(col).is_some_and(|c| c.is_wide());
        CopyStep::Done(self.finish_motion(grid, scroll_to, self.cursor_wide))
    }

    fn toggle_selection(&mut self, kind: SelectionKind, grid: GridInfo) -> CopyStep {
        if self.selection_kind == kind {
            self.selection_kind = SelectionKind::None;
            self.anchor = None;
            let mut eff = self.effect(grid, None, self.cursor_wide);
            eff.clear_selection = true;
            return CopyStep::Done(eff);
        }
        if self.selection_kind == SelectionKind::None {
            self.anchor = Some((self.cursor_abs_row, self.cursor_col));
        }
        self.selection_kind = kind;
        CopyStep::Done(self.effect(grid, None, self.cursor_wide))
    }

    fn step_word_forward(
        &mut self,
        row: u64,
        cells: &[CellInfo],
        grid: GridInfo,
        start_class: Option<CharClass>,
        remaining: usize,
        col: Option<usize>,
    ) -> CopyStep {
        let found = if let Some(start_col) = col {
            let mut i = start_col.min(cells.len().saturating_sub(1));
            let init =
                start_class.unwrap_or_else(|| cells.get(i).map_or(CharClass::Blank, |c| c.class()));
            if init != CharClass::Blank {
                while i < cells.len() && (cells[i].is_spacer_tail() || cells[i].class() == init) {
                    i += 1;
                }
            }
            while i < cells.len() && cells[i].class() == CharClass::Blank {
                i += 1;
            }
            (i < cells.len()).then_some(i)
        } else {
            first_non_blank(cells)
        };
        if let Some(i) = found {
            return self.land(row, i, cells, grid, None);
        }
        if remaining > 0 && row < grid.max_row() {
            self.pending = Some(PendingScan::WordForward {
                start_class: Some(CharClass::Blank),
                remaining: remaining - 1,
                col: None,
            });
            return CopyStep::NeedRow(row + 1);
        }
        CopyStep::Done(self.finish_motion(grid, None, false))
    }

    fn step_word_backward(
        &mut self,
        row: u64,
        cells: &[CellInfo],
        grid: GridInfo,
        remaining: usize,
        col: Option<usize>,
    ) -> CopyStep {
        let end = match col {
            Some(0) => None,
            Some(c) => c.min(cells.len()).checked_sub(1),
            None => cells.len().checked_sub(1),
        };
        let found = end.and_then(|mut i| {
            while cells[i].class() == CharClass::Blank {
                i = i.checked_sub(1)?;
            }
            let cls = cells[i].class();
            while i > 0 {
                if cells[i - 1].is_spacer_tail() {
                    if i >= 2 && cells[i - 2].class() == cls {
                        i -= 2;
                        continue;
                    }
                    break;
                }
                if cells[i - 1].class() == cls {
                    i -= 1;
                } else {
                    break;
                }
            }
            Some(if cells[i].is_spacer_tail() && i > 0 { i - 1 } else { i })
        });
        if let Some(i) = found {
            return self.land(row, i, cells, grid, None);
        }
        if remaining > 0 && row > 0 {
            self.pending = Some(PendingScan::WordBackward { remaining: remaining - 1, col: None });
            return CopyStep::NeedRow(row - 1);
        }
        if col != Some(0) && end.is_some() {
            self.cursor_abs_row = grid.to_abs(row);
            self.cursor_col = 0;
        }
        CopyStep::Done(self.finish_motion(grid, None, false))
    }

    fn step_word_end(
        &mut self,
        row: u64,
        cells: &[CellInfo],
        grid: GridInfo,
        remaining: usize,
        col: Option<usize>,
        stepped: bool,
    ) -> CopyStep {
        let mut i = match col {
            Some(c) if !stepped => {
                c.saturating_add(if cells.get(c).is_some_and(|cell| cell.is_wide()) {
                    2
                } else {
                    1
                })
            }
            Some(c) => c,
            None => 0,
        };
        while i < cells.len() && cells[i].class() == CharClass::Blank {
            i += 1;
        }
        if i >= cells.len() {
            if remaining > 0 && row < grid.max_row() {
                self.pending = Some(PendingScan::WordEnd {
                    remaining: remaining - 1,
                    col: None,
                    stepped: true,
                });
                return CopyStep::NeedRow(row + 1);
            }
            return CopyStep::Done(self.finish_motion(grid, None, false));
        }
        let cls = cells[i].class();
        while i + 1 < cells.len() && (cells[i + 1].is_spacer_tail() || cells[i + 1].class() == cls)
        {
            i += 1;
        }
        if cells[i].is_spacer_tail() && i > 0 {
            i -= 1;
        }
        self.land(row, i, cells, grid, None)
    }

    fn is_held_on(&self, grid: GridInfo) -> bool {
        self.held_abs_row.is_some_and(|row| grid.to_screen(row) == grid.viewport_top_row)
    }

    fn reconcile_screen(&mut self, grid: GridInfo) -> bool {
        if self.is_alternate_screen == grid.is_alternate_screen && self.cols == grid.cols {
            return false;
        }
        if self.is_alternate_screen != grid.is_alternate_screen {
            if grid.is_alternate_screen {
                self.held_primary_view = self.is_held_on(self.seen);
                self.held_abs_row = None;
            } else if std::mem::take(&mut self.held_primary_view) {
                self.held_abs_row = Some(grid.to_abs(grid.viewport_top_row));
            }
        }
        self.is_alternate_screen = grid.is_alternate_screen;
        self.cols = grid.cols;
        let had_selection = self.selection_kind != SelectionKind::None;
        self.selection_kind = SelectionKind::None;
        self.anchor = None;
        self.cursor_wide = false;
        let (row, col) = initial_cursor(grid);
        self.cursor_abs_row = grid.to_abs(row);
        self.cursor_col = col;
        had_selection
    }

    fn finish_motion(&self, grid: GridInfo, scroll: Option<u64>, wide: bool) -> CopyEffect {
        let cur_row = grid.to_screen(self.cursor_abs_row);
        let scroll_to =
            scroll.map(|r| r.min(grid.max_vp())).or_else(|| scroll_for_cursor(cur_row, grid));
        self.effect(grid, scroll_to, wide)
    }

    /// Ends copy mode from outside it, as a paste or the chord that started it does.
    pub fn leave(&mut self, grid: GridInfo) -> CopyEffect {
        self.keep_hold_through_resize(grid);
        self.reconcile_screen(grid);
        self.exit_effect(grid, false)
    }

    fn exit_effect(&self, grid: GridInfo, copy: bool) -> CopyEffect {
        // A pane that followed its output before copy mode held it goes back to following. One
        // that somebody scrolled stays where they left it.
        let still_held =
            if grid.is_alternate_screen { self.held_primary_view } else { self.is_held_on(grid) };
        CopyEffect {
            active: false,
            cursor_screen_row: grid.to_screen(self.cursor_abs_row),
            cursor_col: self.cursor_col.min(grid.max_col()),
            cursor_wide: false,
            viewport_top_row: if still_held { grid.max_vp() } else { grid.viewport_top_row },
            total_rows: grid.total_rows,
            mode_label: SelectionKind::None.label(),
            selection: None,
            clear_selection: true,
            scroll_to_row: still_held.then_some(LIVE_BOTTOM),
            copy_selection: copy,
            open_find: false,
        }
    }

    fn effect(&self, grid: GridInfo, scroll_to_row: Option<u64>, cursor_wide: bool) -> CopyEffect {
        let cur_row = grid.to_screen(self.cursor_abs_row);
        let cur_col = self.cursor_col.min(grid.max_col());
        CopyEffect {
            active: true,
            cursor_screen_row: cur_row,
            cursor_col: cur_col,
            cursor_wide,
            viewport_top_row: scroll_to_row.unwrap_or(grid.viewport_top_row).min(grid.max_vp()),
            total_rows: grid.total_rows,
            mode_label: self.selection_kind.label(),
            selection: self.compute_selection(grid, cur_row, cur_col, cursor_wide),
            clear_selection: false,
            scroll_to_row: scroll_to_row.map(|row| grid.scroll_target(row)),
            copy_selection: false,
            open_find: false,
        }
    }

    fn compute_selection(
        &self,
        grid: GridInfo,
        cur_row: u64,
        cur_col: u16,
        cursor_wide: bool,
    ) -> Option<CopySelection> {
        let (a_abs, a_col_raw) = self.anchor?;
        let a_row = grid.to_screen(a_abs);
        let max_col = grid.max_col();
        let a_col = a_col_raw.min(max_col);
        let cur_end = if cursor_wide { cur_col.saturating_add(1).min(max_col) } else { cur_col };
        let (top, bot) = if a_row <= cur_row { (a_row, cur_row) } else { (cur_row, a_row) };
        match self.selection_kind {
            SelectionKind::None => None,
            SelectionKind::Line => Some(CopySelection::new(top, 0, bot, max_col, false)),
            SelectionKind::Char => {
                if (a_row, a_col) <= (cur_row, cur_col) {
                    Some(CopySelection::new(a_row, a_col, cur_row, cur_end, false))
                } else {
                    Some(CopySelection::new(cur_row, cur_col, a_row, a_col, false))
                }
            }
            SelectionKind::Block => {
                let (l, r) = if a_col <= cur_col { (a_col, cur_end) } else { (cur_col, a_col) };
                Some(CopySelection::new(top, l, bot, r, true))
            }
        }
    }
}

fn initial_cursor(grid: GridInfo) -> (u64, u16) {
    let vp_top = grid.viewport_top_row.min(grid.max_vp());
    let vp_end = vp_top.saturating_add(u64::from(grid.rows.saturating_sub(1))).min(grid.max_row());
    if grid.cursor_row >= vp_top && grid.cursor_row <= vp_end {
        (grid.cursor_row, grid.cursor_col.min(grid.max_col()))
    } else {
        (vp_top.saturating_add(u64::from(grid.rows / 2)).min(grid.max_row()), 0)
    }
}

fn scroll_for_cursor(cur_row: u64, grid: GridInfo) -> Option<u64> {
    if grid.rows == 0 || grid.total_rows <= u64::from(grid.rows) {
        return None;
    }
    let vp_top = grid.viewport_top_row.min(grid.max_vp());
    let span = u64::from(grid.rows - 1);
    if cur_row < vp_top {
        Some(cur_row)
    } else if cur_row > vp_top.saturating_add(span) {
        Some(cur_row.saturating_sub(span).min(grid.max_vp()))
    } else {
        None
    }
}

fn apply_delta(value: u64, delta: i64, max: u64) -> u64 {
    if delta < 0 {
        value.saturating_sub(delta.unsigned_abs())
    } else {
        value.saturating_add(delta.unsigned_abs()).min(max)
    }
}

fn first_non_blank(cells: &[CellInfo]) -> Option<usize> {
    cells.iter().position(|c| c.class() != CharClass::Blank)
}

fn last_non_blank(cells: &[CellInfo]) -> Option<usize> {
    let i = cells.iter().rposition(|c| c.class() != CharClass::Blank)?;
    Some(if cells[i].is_spacer_tail() && i > 0 { i - 1 } else { i })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeGrid {
        info: GridInfo,
        lines: Vec<Vec<CellInfo>>,
    }

    impl FakeGrid {
        fn new(cols: u16, rows: u16, text_lines: &[&str]) -> Self {
            let mut lines = Vec::new();
            for line in text_lines {
                let mut row = vec![CellInfo::default(); usize::from(cols)];
                let mut x = 0;
                for ch in line.chars() {
                    if x >= usize::from(cols) {
                        break;
                    }
                    let is_wide = !ch.is_ascii() && ch > '\u{1100}';
                    row[x] = CellInfo {
                        codepoint: ch as u32,
                        flags: CELL_HAS_TEXT | if is_wide { CELL_WIDE } else { 0 },
                    };
                    x += 1;
                    if is_wide && x < usize::from(cols) {
                        row[x] = CellInfo { codepoint: 0, flags: CELL_SPACER_TAIL };
                        x += 1;
                    }
                }
                lines.push(row);
            }
            let total_rows = lines.len() as u64;
            let viewport_top_row = total_rows.saturating_sub(u64::from(rows));
            Self {
                info: GridInfo {
                    cols,
                    rows,
                    total_rows,
                    viewport_top_row,
                    rows_trimmed: 0,
                    cursor_col: 0,
                    cursor_row: total_rows.saturating_sub(1),
                    is_alternate_screen: false,
                },
                lines,
            }
        }

        #[allow(clippy::needless_pass_by_value)]
        fn drive(&mut self, mode: &mut CopyMode, key: KeyEvent) -> CopyEffect {
            let mut step = mode.handle_key(&key, self.info);
            let mut guard = 0;
            loop {
                match step {
                    CopyStep::Done(effect) => {
                        if let Some(vp) = effect.scroll_to_row {
                            self.info.viewport_top_row = vp;
                        }
                        return effect;
                    }
                    CopyStep::NeedRow(r) => {
                        guard += 1;
                        assert!(guard <= MAX_WORD_SCAN_ROWS + 4, "row scan loop did not bound");
                        let row = usize::try_from(r)
                            .ok()
                            .and_then(|idx| self.lines.get(idx))
                            .map_or(&[][..], Vec::as_slice);
                        step = mode.supply_row(r, row, self.info);
                    }
                }
            }
        }
    }

    fn text_key(s: &str, shifted: bool) -> KeyEvent {
        KeyEvent {
            action: KeyAction::Press,
            key: Key::Unidentified,
            modifiers: if shifted { Modifiers::SHIFT } else { Modifiers::NONE },
            text: s.to_string(),
            ..KeyEvent::default()
        }
    }

    fn ctrl_key(key: Key) -> KeyEvent {
        KeyEvent {
            action: KeyAction::Press,
            key,
            modifiers: Modifiers::CONTROL,
            ..KeyEvent::default()
        }
    }

    #[test]
    fn enters_at_visible_cursor_or_viewport_middle_when_scrolled() {
        let mut grid = FakeGrid::new(20, 4, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        grid.info.cursor_row = 5;
        grid.info.cursor_col = 3;
        let (_, eff) = CopyMode::enter(grid.info);
        assert!(eff.active);
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (5, 3));
        assert_eq!(eff.mode_label, "COPY");

        grid.info.viewport_top_row = 0;
        let (_, eff) = CopyMode::enter(grid.info);
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (2, 0));
    }

    #[test]
    fn new_output_leaves_the_view_where_it_was() {
        let mut grid = FakeGrid::new(20, 3, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        let (mut mode, _) = CopyMode::enter(grid.info);
        let eff = grid.drive(&mut mode, text_key("k", false));
        assert_eq!((eff.cursor_screen_row, eff.scroll_to_row), (4, None));

        // Four lines arrive and the terminal, at its bottom, follows them.
        grid.info.total_rows = 10;
        grid.info.viewport_top_row = 7;
        let eff = mode.sync(grid.info, false);
        assert_eq!((eff.cursor_screen_row, eff.scroll_to_row), (4, Some(3)));
        assert_eq!(eff.viewport_top_row, 3);

        // It stays there while more arrives, with the scrollback full and dropping its oldest.
        grid.info.viewport_top_row = 1;
        grid.info.rows_trimmed = 2;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, None);

        // Somebody who scrolls back to the bottom is held there in turn.
        grid.info.viewport_top_row = 7;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, None);
        grid.info.rows_trimmed = 4;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, Some(5));
    }

    #[test]
    fn leaving_goes_back_to_following_only_a_view_copy_mode_held() {
        let mut grid = FakeGrid::new(20, 3, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        let (mut mode, _) = CopyMode::enter(grid.info);
        assert_eq!(mode.leave(grid.info).scroll_to_row, None);

        grid.info.total_rows = 10;
        grid.info.viewport_top_row = 7;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, Some(3));
        grid.info.viewport_top_row = 3;
        grid.info.total_rows = 12;
        assert_eq!(mode.leave(grid.info).scroll_to_row, Some(LIVE_BOTTOM));
        let eff = grid.drive(&mut mode, text_key("q", false));
        assert_eq!((eff.scroll_to_row, eff.viewport_top_row), (Some(LIVE_BOTTOM), 9));

        grid.info.viewport_top_row = 1;
        assert_eq!(mode.leave(grid.info).scroll_to_row, None);
    }

    #[test]
    fn leaving_on_the_alternate_screen_keeps_the_primary_view_return_to_bottom() {
        let mut grid = FakeGrid::new(20, 3, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        let (mut mode, _) = CopyMode::enter(grid.info);
        grid.info.total_rows = 10;
        grid.info.viewport_top_row = 7;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, Some(3));
        grid.info.viewport_top_row = 3;
        let _ = mode.sync(grid.info, false);

        // Program switches to the alternate screen while primary is held.
        let alt = GridInfo {
            cols: 20,
            rows: 3,
            total_rows: 3,
            viewport_top_row: 0,
            rows_trimmed: 0,
            cursor_col: 0,
            cursor_row: 0,
            is_alternate_screen: true,
        };
        assert_eq!(mode.clone().leave(alt).scroll_to_row, Some(LIVE_BOTTOM));

        let _ = mode.sync(alt, false);
        assert_eq!(mode.clone().leave(alt).scroll_to_row, Some(LIVE_BOTTOM));
        let mut alt_grid = FakeGrid::new(20, 3, &["a", "b", "c"]);
        alt_grid.info = alt;
        assert_eq!(
            alt_grid.drive(&mut mode.clone(), text_key("q", false)).scroll_to_row,
            Some(LIVE_BOTTOM)
        );

        // If the program exits the alternate screen while copy mode is still active, leaving
        // still returns to bottom unless the user scrolls away on the primary screen.
        let _ = mode.sync(grid.info, false);
        assert_eq!(mode.clone().leave(grid.info).scroll_to_row, Some(LIVE_BOTTOM));
        grid.info.viewport_top_row = 1;
        assert_eq!(mode.leave(grid.info).scroll_to_row, None);

        // A primary screen scrolled manually before switching to the alternate screen is not
        // treated as held.
        let mut scrolled = FakeGrid::new(20, 3, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        let (mut manual, _) = CopyMode::enter(scrolled.info);
        scrolled.info.viewport_top_row = 1;
        let _ = manual.sync(scrolled.info, false);
        let _ = manual.sync(alt, false);
        assert_eq!(manual.leave(alt).scroll_to_row, None);
    }

    #[test]
    fn a_held_view_goes_back_to_following_after_a_resize() {
        let mut grid = FakeGrid::new(20, 3, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        let (mut mode, _) = CopyMode::enter(grid.info);
        grid.info.total_rows = 10;
        grid.info.viewport_top_row = 7;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, Some(3));

        grid.info.cols = 10;
        grid.info.total_rows = 18;
        grid.info.viewport_top_row = 5;
        assert_eq!(mode.clone().leave(grid.info).scroll_to_row, Some(LIVE_BOTTOM));
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, None);
        assert_eq!(mode.leave(grid.info).scroll_to_row, Some(LIVE_BOTTOM));
    }

    #[test]
    fn a_key_that_comes_before_the_sync_keeps_the_view_too() {
        let mut grid = FakeGrid::new(20, 3, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        let (mut mode, _) = CopyMode::enter(grid.info);
        grid.info.total_rows = 16;
        grid.info.viewport_top_row = 13;
        let eff = grid.drive(&mut mode, text_key("v", false));
        assert_eq!((eff.cursor_screen_row, eff.scroll_to_row), (5, Some(3)));
        assert_eq!(eff.viewport_top_row, 3);

        grid.info.viewport_top_row = 3;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, None);
        assert_eq!(mode.leave(grid.info).scroll_to_row, Some(LIVE_BOTTOM));
    }

    #[test]
    fn a_resize_at_the_bottom_does_not_move_the_view() {
        let mut grid = FakeGrid::new(20, 3, &["r0", "r1", "r2", "r3", "r4", "r5"]);
        let (mut mode, _) = CopyMode::enter(grid.info);
        grid.info.cols = 10;
        grid.info.total_rows = 9;
        grid.info.viewport_top_row = 6;
        assert_eq!(mode.sync(grid.info, false).scroll_to_row, None);
    }

    #[test]
    fn either_enter_copies() {
        for key in [Key::Enter, Key::NumpadEnter] {
            assert_eq!(
                CopyKeymap.resolve(&KeyEvent::press(key)),
                Some(CopyCommand::Copy),
                "{key:?}"
            );
        }
    }

    #[test]
    fn hjkl_arrows_and_line_motions_clamp_and_scroll() {
        let mut grid = FakeGrid::new(20, 3, &["  foo bar  ", "second", "third", "fourth"]);
        grid.info.cursor_row = 3;
        grid.info.cursor_col = 2;
        let (mut mode, _) = CopyMode::enter(grid.info);

        let eff = grid.drive(&mut mode, KeyEvent::press(Key::ArrowUp));
        assert_eq!(eff.cursor_screen_row, 2);
        let eff = grid.drive(&mut mode, text_key("k", false));
        assert_eq!(eff.cursor_screen_row, 1);
        let eff = grid.drive(&mut mode, text_key("k", false));
        assert_eq!(eff.cursor_screen_row, 0);
        assert_eq!(eff.scroll_to_row, Some(0));

        let eff = grid.drive(&mut mode, text_key("^", true));
        assert_eq!(eff.cursor_col, 2);
        let eff = grid.drive(&mut mode, text_key("$", true));
        assert_eq!(eff.cursor_col, 8);
        let eff = grid.drive(&mut mode, text_key("0", false));
        assert_eq!(eff.cursor_col, 0);
    }

    #[test]
    fn word_motions_cross_lines_and_handle_punctuation() {
        let mut grid = FakeGrid::new(20, 4, &["foo.bar", "", "  baz qux"]);
        grid.info.cursor_row = 0;
        grid.info.cursor_col = 0;
        grid.info.viewport_top_row = 0;
        let (mut mode, _) = CopyMode::enter(grid.info);

        assert_eq!(grid.drive(&mut mode, text_key("w", false)).cursor_col, 3); // '.'
        assert_eq!(grid.drive(&mut mode, text_key("w", false)).cursor_col, 4); // 'bar'
        let eff = grid.drive(&mut mode, text_key("w", false)); // skips blank row -> 'baz'
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (2, 2));
        let eff = grid.drive(&mut mode, text_key("e", false)); // end of 'baz'
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (2, 4));
        let eff = grid.drive(&mut mode, text_key("b", false)); // start of 'baz'
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (2, 2));
        let eff = grid.drive(&mut mode, text_key("b", false)); // back across blank row -> 'bar'
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (0, 4));
    }

    #[test]
    fn page_top_and_bottom_motions() {
        let mut grid = FakeGrid::new(10, 4, &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"]);
        grid.info.cursor_row = 9;
        let (mut mode, _) = CopyMode::enter(grid.info);

        let eff = grid.drive(&mut mode, ctrl_key(Key::KeyU));
        assert_eq!(eff.cursor_screen_row, 7);
        assert_eq!(eff.scroll_to_row, Some(4));

        let eff = grid.drive(&mut mode, ctrl_key(Key::KeyB));
        assert_eq!(eff.cursor_screen_row, 3);
        assert_eq!(eff.scroll_to_row, Some(0));

        let eff = grid.drive(&mut mode, text_key("G", true));
        assert_eq!(eff.cursor_screen_row, 9);
        assert_eq!(eff.scroll_to_row, Some(LIVE_BOTTOM));

        let eff = grid.drive(&mut mode, text_key("g", false));
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (0, 0));
        assert_eq!(eff.scroll_to_row, Some(0));
    }

    #[test]
    fn char_line_block_selection_swap_copy_and_escape() {
        let mut grid = FakeGrid::new(10, 4, &["0123456789", "abcdefghij", "klmnopqrst"]);
        grid.info.cursor_row = 0;
        grid.info.cursor_col = 2;
        grid.info.viewport_top_row = 0;
        let (mut mode, _) = CopyMode::enter(grid.info);

        let eff = grid.drive(&mut mode, text_key("v", false));
        assert_eq!(eff.mode_label, "VISUAL");
        assert_eq!(
            eff.selection,
            Some(CopySelection {
                start_row: 0,
                start_col: 2,
                end_row: 0,
                end_col: 2,
                rectangle: false
            })
        );

        let _ = grid.drive(&mut mode, text_key("j", false));
        let eff = grid.drive(&mut mode, text_key("l", false));
        assert_eq!(
            eff.selection,
            Some(CopySelection {
                start_row: 0,
                start_col: 2,
                end_row: 1,
                end_col: 3,
                rectangle: false
            })
        );

        // Swap ends puts cursor at original anchor (0, 2).
        let eff = grid.drive(&mut mode, text_key("o", false));
        assert_eq!((eff.cursor_screen_row, eff.cursor_col), (0, 2));

        // Switch to linewise selection.
        let eff = grid.drive(&mut mode, text_key("V", true));
        assert_eq!(eff.mode_label, "LINE");
        assert_eq!(
            eff.selection,
            Some(CopySelection {
                start_row: 0,
                start_col: 0,
                end_row: 1,
                end_col: 9,
                rectangle: false
            })
        );

        // Switch to block selection.
        let eff = grid.drive(&mut mode, ctrl_key(Key::KeyV));
        assert_eq!(eff.mode_label, "BLOCK");
        assert_eq!(
            eff.selection,
            Some(CopySelection {
                start_row: 0,
                start_col: 2,
                end_row: 1,
                end_col: 3,
                rectangle: true
            })
        );

        // Yank copies and leaves copy mode.
        let eff = grid.drive(&mut mode, text_key("y", false));
        assert!(!eff.active);
        assert!(eff.copy_selection);
        assert!(eff.clear_selection);

        // Esc always leaves even with an active selection.
        let (mut mode2, _) = CopyMode::enter(grid.info);
        grid.drive(&mut mode2, text_key("v", false));
        let eff = grid.drive(&mut mode2, KeyEvent::press(Key::Escape));
        assert!(!eff.active);
        assert!(!eff.copy_selection);
        assert!(eff.clear_selection);
    }

    #[test]
    fn selection_and_cursor_stay_pinned_across_output_and_trimming() {
        let mut grid = FakeGrid::new(10, 3, &["a", "b", "c", "d", "e"]);
        grid.info.cursor_row = 2;
        grid.info.cursor_col = 0;
        grid.info.viewport_top_row = 2;
        let (mut mode, _) = CopyMode::enter(grid.info);
        grid.drive(&mut mode, text_key("v", false));
        grid.drive(&mut mode, text_key("j", false));

        // Two new lines arrive at bottom and one old row is trimmed from top.
        grid.lines.remove(0);
        grid.lines.push(vec![CellInfo::default(); 10]);
        grid.lines.push(vec![CellInfo::default(); 10]);
        grid.info.rows_trimmed += 1;
        grid.info.total_rows = grid.lines.len() as u64;

        // Anchor was abs_row 2 -> now screen_row 1; cursor was abs_row 3 -> now screen_row 2.
        let eff = mode.sync(grid.info, false);
        assert_eq!(eff.cursor_screen_row, 2);
        assert_eq!(
            eff.selection,
            Some(CopySelection {
                start_row: 1,
                start_col: 0,
                end_row: 2,
                end_col: 0,
                rectangle: false
            })
        );
    }

    #[test]
    fn wide_character_skips_spacer_tail_and_extends_selection() {
        let mut grid = FakeGrid::new(10, 2, &["a界b"]);
        grid.info.cursor_row = 0;
        grid.info.cursor_col = 0;
        grid.info.viewport_top_row = 0;
        let (mut mode, _) = CopyMode::enter(grid.info);

        let eff = grid.drive(&mut mode, text_key("l", false));
        assert_eq!(eff.cursor_col, 1);
        assert!(eff.cursor_wide);

        let eff = grid.drive(&mut mode, text_key("l", false));
        assert_eq!(eff.cursor_col, 3); // skipped spacer_tail at col 2
        assert!(!eff.cursor_wide);

        let eff = grid.drive(&mut mode, text_key("h", false));
        assert_eq!(eff.cursor_col, 1); // snapped from spacer_tail col 2 to head col 1
        assert!(eff.cursor_wide);

        // Starting visual selection or syncing on a wide cell preserves cursor_wide.
        let eff = grid.drive(&mut mode, text_key("v", false));
        assert!(eff.cursor_wide);
        assert_eq!(eff.selection, Some(CopySelection::new(0, 1, 0, 2, false)));
        let eff = mode.sync(grid.info, false);
        assert!(eff.cursor_wide);
    }

    #[test]
    fn word_backward_stops_at_wide_word_after_wide_punctuation() {
        let mut grid = FakeGrid::new(10, 2, &["。漢 x"]);
        grid.info.cursor_row = 0;
        grid.info.cursor_col = 4; // space after '漢' (cols 0-1 '。', cols 2-3 '漢', col 4 ' ')
        grid.info.viewport_top_row = 0;
        let (mut mode, _) = CopyMode::enter(grid.info);

        let eff = grid.drive(&mut mode, text_key("b", false));
        assert_eq!(eff.cursor_col, 2); // start of '漢', not '。'
        assert!(eff.cursor_wide);

        let eff = grid.drive(&mut mode, text_key("b", false));
        assert_eq!(eff.cursor_col, 0); // start of '。'
        assert!(eff.cursor_wide);
    }

    #[test]
    fn column_width_change_clears_stale_selection_after_reflow() {
        let mut grid = FakeGrid::new(20, 4, &["line0", "line1", "line2", "line3"]);
        grid.info.cursor_row = 3;
        let (mut mode, _) = CopyMode::enter(grid.info);
        grid.drive(&mut mode, text_key("v", false));

        grid.info.cols = 12;
        grid.info.viewport_top_row = 0;
        grid.info.cursor_row = 2;
        let eff = mode.sync(grid.info, false);
        assert!(eff.active);
        assert!(eff.selection.is_none());
        assert!(eff.clear_selection);
        assert_eq!(eff.cursor_screen_row, 2);
    }

    #[test]
    fn paging_after_wheel_scroll_clamps_cursor_into_new_viewport() {
        let lines: Vec<&str> = vec!["row"; 100];
        let mut grid = FakeGrid::new(10, 10, &lines);
        grid.info.cursor_row = 99;
        let (mut mode, _) = CopyMode::enter(grid.info);

        // User scrolled up to row 20 with the mouse wheel, leaving cursor at row 99.
        grid.info.viewport_top_row = 20;
        let eff = grid.drive(&mut mode, KeyEvent::press(Key::PageUp));
        assert_eq!(eff.scroll_to_row, Some(10));
        assert!((10..=19).contains(&eff.cursor_screen_row));
    }

    #[test]
    fn alternate_screen_switch_clears_stale_selection() {
        let mut grid = FakeGrid::new(10, 3, &["a", "b", "c", "d"]);
        grid.info.cursor_row = 3;
        let (mut mode, _) = CopyMode::enter(grid.info);
        grid.drive(&mut mode, text_key("v", false));

        grid.info.is_alternate_screen = true;
        grid.info.total_rows = 3;
        grid.info.viewport_top_row = 0;
        grid.info.rows_trimmed = 0;
        grid.info.cursor_row = 1;
        let eff = mode.sync(grid.info, false);
        assert!(eff.active);
        assert!(eff.selection.is_none());
        assert!(eff.clear_selection);
        assert_eq!(eff.cursor_screen_row, 1);
    }

    #[test]
    fn slash_opens_find_and_sync_clamps_into_scrolled_viewport() {
        let mut grid = FakeGrid::new(10, 3, &["0", "1", "2", "3", "4", "5"]);
        grid.info.cursor_row = 5;
        let (mut mode, _) = CopyMode::enter(grid.info);
        let eff = grid.drive(&mut mode, text_key("/", false));
        assert!(eff.active);
        assert!(eff.open_find);

        // Find scrolled viewport up to rows 0..2.
        grid.info.viewport_top_row = 0;
        let eff = mode.sync(grid.info, true);
        assert_eq!(eff.cursor_screen_row, 2);
    }
}
