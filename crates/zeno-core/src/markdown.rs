//! A message's Markdown, parsed once into a small tree any shell can draw (MIP-9, section 7;
//! Fencil: core-builds-conversation-models-and-markdown).
//!
//! Agents write Markdown, and the human reads it in views the shell draws rather than in a
//! terminal, so somebody has to decide what `**done**` or a fenced block is. That is decided
//! here, where the core's suite can see it, and not in each platform's shell: a macOS shell
//! that leaned on `AttributedString(markdown:)` would make the rules Apple's, and a Linux shell
//! would have to guess them again. The tree names no platform type, and crosses the seam as
//! protobuf.
//!
//! It holds only what a message needs - paragraphs, lists, quotes, code blocks, tables, and runs of
//! text that are emphasized, strong, code or a link - so everything else CommonMark can say is folded
//! into those: a heading is a strong paragraph, HTML is the text it was written as.
//!
//! A line break in the source is one in the message, where `CommonMark` would join the lines: an
//! agent that lists four things on four lines means four lines. The exception is a paragraph
//! wrapped by hand ([`is_wrapped`]), whose lines are joined. A Markdown canvas is a document
//! rather than a message, and joins them all.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// One block of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Paragraph(Vec<Run>),
    List(List),
    Code(Code),
    Table(Table),
    Quote(Vec<Block>),
}

/// The most columns a table is drawn with. A pane or a banner leaves each column of a wider one
/// too little room to read, or none, so its rows are lines of text instead.
const MAX_TABLE_COLUMNS: usize = 8;

/// The most lists and quotes one block may be inside. Each is up to three of the messages it crosses
/// the seam in, and a protobuf reader refuses anything nested past 100, with all that came beside
/// it.
const MAX_CONTAINER_DEPTH: usize = 16;

/// A table's rows from the top, the first its header, each with as many cells as the header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    pub rows: Vec<Vec<Vec<Run>>>,
}

/// A bulleted list, or a numbered one counting from `start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    pub start: Option<u64>,
    pub items: Vec<Vec<Block>>,
}

/// A code block, with the language its fence named, empty when it named none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub language: String,
    pub text: String,
}

/// Text in one style. A line break is a `\n` inside it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub emphasis: bool,
    pub strong: bool,
    pub code: bool,
    pub link: Option<String>,
}

impl Run {
    fn same_style(&self, other: &Run) -> bool {
        (self.emphasis, self.strong, self.code, &self.link)
            == (other.emphasis, other.strong, other.code, &other.link)
    }
}

/// Parses `source` as CommonMark with tables.
pub fn parse(source: &str) -> Vec<Block> {
    let mut builder =
        Builder { source, frames: vec![Frame::Blocks(Vec::new())], ..Builder::default() };
    for (event, at) in Parser::new_ext(source, Options::ENABLE_TABLES).into_offset_iter() {
        builder.at = at;
        builder.take(event);
    }
    builder.finish()
}

/// The longest line a paragraph needs before it is taken for one wrapped by hand, in characters.
const LEAST_WRAP_WIDTH: usize = 60;

/// How many characters short of full a wrapped line may be. A model wraps by eye, and now and then
/// breaks a short word early.
const WRAP_SLACK: usize = 6;

/// Whether `lines`, a paragraph's as they stand in the source, were filled to a width: every line
/// but the last had no room for the first word of the next. A line in `broken` ends where the
/// writer asked for a break, so it may be short.
///
/// A long sentence above a shorter one passes that too, so lines that each end a sentence are
/// taken as written. Few wrapped paragraphs of three lines or more break only at sentence ends.
fn is_wrapped(lines: &[&str], broken: &[bool]) -> bool {
    let width = |line: &str| line.trim_end().chars().count();
    let longest = lines.iter().map(|line| width(line)).max().unwrap_or(0);
    let filled = |(line, next): (&&str, &&str)| {
        let next = next.trim_start_matches(|mark: char| mark == '>' || mark.is_whitespace());
        let word = next.split_whitespace().next().unwrap_or_default();
        width(line) + 1 + word.chars().count() + WRAP_SLACK > longest
    };
    let ends_a_sentence = |line: &str| {
        line.trim_end()
            .trim_end_matches(['"', '\'', ')', '*', '`', '_'])
            .ends_with(['.', '!', '?', ':'])
    };
    let mut soft = lines.iter().zip(&lines[1..]).zip(broken).filter(|(_, broken)| !**broken);
    longest >= LEAST_WRAP_WIDTH
        && soft.clone().all(|(pair, _)| filled(pair))
        && soft.any(|((line, _), _)| !ends_a_sentence(line))
}

/// The first `lines` lines of `blocks`, and whether anything was left out.
///
/// A line is what the source would show on one: each line of a paragraph,
/// each line of a code block, each row of a table, and at least one per list item. A long
/// paragraph without breaks is one line here and several on screen, which the shell's own wrapping
/// decides.
pub fn leading(blocks: &[Block], lines: usize) -> (Vec<Block>, bool) {
    let mut budget = lines;
    let kept = take_blocks(blocks, &mut budget);
    let cut = kept != blocks;
    (kept, cut)
}

/// `blocks` as text with no markup: a line for each line drawn, a list's items keeping their
/// bullets or numbers and a table's cells apart.
pub fn plain(blocks: &[Block]) -> String {
    blocks.iter().map(plain_block).collect::<Vec<_>>().join("\n")
}

fn plain_block(block: &Block) -> String {
    match block {
        Block::Paragraph(runs) => plain_runs(runs),
        Block::Code(code) => code.text.clone(),
        Block::Quote(blocks) => plain(blocks),
        Block::Table(table) => {
            let row = |row: &Vec<Vec<Run>>| {
                row.iter().map(|cell| plain_runs(cell)).collect::<Vec<_>>().join(" | ")
            };
            table.rows.iter().map(row).collect::<Vec<_>>().join("\n")
        }
        Block::List(list) => {
            let item = |(index, item): (u64, &Vec<Block>)| match list.start {
                Some(start) => format!("{}. {}", start.saturating_add(index), plain(item)),
                None => format!("• {}", plain(item)),
            };
            (0..).zip(&list.items).map(item).collect::<Vec<_>>().join("\n")
        }
    }
}

fn plain_runs(runs: &[Run]) -> String {
    runs.iter().map(|run| run.text.as_str()).collect()
}

fn take_blocks(blocks: &[Block], budget: &mut usize) -> Vec<Block> {
    let mut kept = Vec::new();
    for block in blocks {
        if *budget == 0 {
            break;
        }
        match block {
            Block::Paragraph(runs) => kept.push(Block::Paragraph(take_runs(runs, budget))),
            Block::Code(code) => {
                let all: Vec<&str> = code.text.split('\n').collect();
                let taken = all.len().min(*budget);
                *budget -= taken;
                kept.push(Block::Code(Code {
                    language: code.language.clone(),
                    text: all[..taken].join("\n"),
                }));
            }
            Block::Table(table) => {
                let taken = table.rows.len().min(*budget);
                *budget -= taken;
                kept.push(Block::Table(Table { rows: table.rows[..taken].to_vec() }));
            }
            Block::Quote(blocks) => kept.push(Block::Quote(take_blocks(blocks, budget))),
            Block::List(list) => {
                let mut items = Vec::new();
                for item in &list.items {
                    if *budget == 0 {
                        break;
                    }
                    let item_kept = take_blocks(item, budget);
                    if item_kept.is_empty() {
                        // An empty item still takes its line.
                        *budget -= 1;
                    }
                    items.push(item_kept);
                }
                kept.push(Block::List(List { start: list.start, items }));
            }
        }
    }
    kept
}

fn take_runs(runs: &[Run], budget: &mut usize) -> Vec<Run> {
    let mut kept: Vec<Run> = Vec::new();
    *budget -= 1;
    for run in runs {
        let mut text = String::new();
        let mut stopped = false;
        for (index, piece) in run.text.split('\n').enumerate() {
            if index > 0 {
                if *budget == 0 {
                    stopped = true;
                    break;
                }
                *budget -= 1;
                text.push('\n');
            }
            text.push_str(piece);
        }
        if !text.is_empty() {
            kept.push(Run { text, ..run.clone() });
        }
        if stopped {
            break;
        }
    }
    kept
}

/// Where blocks are being collected: the message itself, or a list item or a quote inside
/// it.
#[derive(Debug)]
enum Frame {
    Blocks(Vec<Block>),
    List { start: Option<u64>, items: Vec<Vec<Block>> },
}

#[derive(Debug, Default)]
struct Builder<'a> {
    source: &'a str,
    /// Where in `source` the event being taken stands.
    at: Range<usize>,
    /// What `runs` was written from, and where in `source` its hard breaks are.
    written: Option<Range<usize>>,
    hard_breaks: Vec<usize>,
    /// The soft breaks in `runs`, each by its run and where in the run's text it is.
    soft_breaks: Vec<(usize, usize)>,
    frames: Vec<Frame>,
    /// How many lists and quotes are open. One past [`MAX_CONTAINER_DEPTH`] has no frame, so its
    /// blocks go into the container around it.
    depth: usize,
    /// The paragraph being written, opened by the first inline text when the source has no
    /// paragraph around it, as a tight list item's text does.
    runs: Option<Vec<Run>>,
    code: Option<Code>,
    table: Option<Table>,
    emphasis: usize,
    strong: usize,
    headings: usize,
    links: Vec<String>,
}

impl Builder<'_> {
    fn take(&mut self, event: Event<'_>) {
        if let Some(code) = &mut self.code {
            match event {
                Event::Text(text) => code.text.push_str(&text),
                Event::End(TagEnd::CodeBlock) => {
                    let mut code = self.code.take().unwrap_or_else(|| unreachable!());
                    if code.text.ends_with('\n') {
                        code.text.pop();
                    }
                    self.push_block(Block::Code(code));
                }
                _ => {}
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text, false),
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.text(&text, true);
            }
            Event::Html(text) | Event::InlineHtml(text) => {
                self.text(&text, false);
            }
            Event::FootnoteReference(name) => self.text(&format!("[^{name}]"), false),
            Event::TaskListMarker(done) => self.text(if done { "[x] " } else { "[ ] " }, false),
            Event::SoftBreak => {
                self.text("\n", false);
                if let Some(runs) = &self.runs
                    && let Some(run) = runs.last()
                {
                    self.soft_breaks.push((runs.len() - 1, run.text.len() - 1));
                }
            }
            Event::HardBreak => {
                self.hard_breaks.push(self.at.start);
                self.text("\n", false);
            }
            Event::Rule => self.close_paragraph(),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.close_paragraph(),
            Tag::Heading { .. } => {
                self.close_paragraph();
                self.headings += 1;
            }
            Tag::CodeBlock(kind) => {
                self.close_paragraph();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or_default().to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some(Code { language, text: String::new() });
            }
            Tag::List(start) => {
                self.close_paragraph();
                self.depth += 1;
                self.push_frame(Frame::List { start, items: Vec::new() });
            }
            Tag::BlockQuote(_) => {
                self.close_paragraph();
                self.depth += 1;
                self.push_frame(Frame::Blocks(Vec::new()));
            }
            Tag::Item => {
                self.close_paragraph();
                self.push_frame(Frame::Blocks(Vec::new()));
            }
            Tag::Table(_) => {
                self.close_paragraph();
                self.table = Some(Table::default());
            }
            Tag::TableHead => {
                self.headings += 1;
                self.start_row();
            }
            Tag::TableRow => self.start_row(),
            Tag::Emphasis => self.emphasis += 1,
            Tag::Strong => self.strong += 1,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push(dest_url.to_string());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.close_paragraph(),
            TagEnd::HtmlBlock => {
                if let Some(run) = self.runs.as_mut().and_then(|runs| runs.last_mut()) {
                    run.text.truncate(run.text.trim_end_matches('\n').len());
                }
                self.close_paragraph();
            }
            TagEnd::BlockQuote(_) => {
                self.close_paragraph();
                if let Some(Frame::Blocks(blocks)) = self.pop_frame()
                    && !blocks.is_empty()
                {
                    self.push_block(Block::Quote(blocks));
                }
                self.depth -= 1;
            }
            TagEnd::Heading(_) => {
                self.close_paragraph();
                self.headings = self.headings.saturating_sub(1);
            }
            TagEnd::Item => {
                self.close_paragraph();
                if let Some(Frame::Blocks(blocks)) = self.pop_frame()
                    && let Some(Frame::List { items, .. }) = self.frames.last_mut()
                {
                    items.push(blocks);
                }
            }
            TagEnd::List(_) => {
                self.close_paragraph();
                if let Some(Frame::List { start, items }) = self.pop_frame() {
                    self.push_block(Block::List(List { start, items }));
                }
                self.depth -= 1;
            }
            TagEnd::TableHead => self.headings = self.headings.saturating_sub(1),
            TagEnd::TableCell => {
                let cell = self.runs.take().unwrap_or_default();
                self.written = None;
                if let Some(row) = self.table.as_mut().and_then(|table| table.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.push_table(table);
                }
            }
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Link | TagEnd::Image => {
                self.links.pop();
            }
            _ => {}
        }
    }

    fn text(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        let run = Run {
            text: text.to_string(),
            emphasis: self.emphasis > 0,
            strong: self.strong > 0 || self.headings > 0,
            code,
            link: self.links.last().cloned(),
        };
        self.push_run(run);
        let written = self.written.get_or_insert_with(|| self.at.clone());
        written.end = written.end.max(self.at.end);
    }

    /// Joins the lines of the paragraph being written if they were wrapped by hand.
    fn join_wrapped_lines(&mut self) {
        let soft_breaks = std::mem::take(&mut self.soft_breaks);
        let hard_breaks = std::mem::take(&mut self.hard_breaks);
        let (Some(written), Some(runs)) = (self.written.take(), &mut self.runs) else { return };
        if soft_breaks.is_empty() {
            return;
        }
        let start = self.source[..written.start].rfind('\n').map_or(0, |at| at + 1);
        let rest = &self.source[written.end..];
        let end = written.end + rest.find('\n').unwrap_or(rest.len());
        let mut line_end = start;
        // Both are in the order of the source, so one pass over them pairs each with its line.
        let mut hard_breaks = hard_breaks.into_iter().peekable();
        let (lines, broken): (Vec<&str>, Vec<bool>) = self.source[start..end]
            .split_inclusive('\n')
            .map(|line| {
                line_end += line.len();
                let mut broken = false;
                while hard_breaks.next_if(|hard| *hard < line_end).is_some() {
                    broken = true;
                }
                (line, broken)
            })
            .unzip();
        if is_wrapped(&lines, &broken) {
            for (run, at) in soft_breaks {
                runs[run].text.replace_range(at..=at, " ");
            }
        }
    }

    fn push_run(&mut self, run: Run) {
        let runs = self.runs.get_or_insert_with(Vec::new);
        match runs.last_mut() {
            Some(last) if last.same_style(&run) => last.text.push_str(&run.text),
            _ => runs.push(run),
        }
    }

    fn start_row(&mut self) {
        if let Some(table) = &mut self.table {
            table.rows.push(Vec::new());
        }
    }

    fn push_table(&mut self, table: Table) {
        if table.rows.first().is_none_or(|header| header.len() <= MAX_TABLE_COLUMNS) {
            self.push_block(Block::Table(table));
            return;
        }
        for (index, row) in table.rows.into_iter().enumerate() {
            if index > 0 {
                self.push_run(Run { text: "\n".into(), ..Run::default() });
            }
            for (index, cell) in row.into_iter().enumerate() {
                if index > 0 {
                    self.push_run(Run { text: " | ".into(), ..Run::default() });
                }
                for run in cell {
                    self.push_run(run);
                }
            }
        }
        self.close_paragraph();
    }

    fn close_paragraph(&mut self) {
        self.join_wrapped_lines();
        if let Some(runs) = self.runs.take().filter(|runs| !runs.is_empty()) {
            self.push_block(Block::Paragraph(runs));
        }
    }

    fn push_frame(&mut self, frame: Frame) {
        if self.depth <= MAX_CONTAINER_DEPTH {
            self.frames.push(frame);
        }
    }

    /// The innermost open container's frame, if it was given one.
    fn pop_frame(&mut self) -> Option<Frame> {
        (self.depth <= MAX_CONTAINER_DEPTH).then(|| self.frames.pop()).flatten()
    }

    fn push_block(&mut self, block: Block) {
        match self.frames.last_mut() {
            Some(Frame::Blocks(blocks)) => blocks.push(block),
            // Blocks arrive only inside a list's items, never in the list itself, and the
            // message's own frame is never popped.
            Some(Frame::List { .. }) | None => {}
        }
    }

    fn finish(mut self) -> Vec<Block> {
        self.close_paragraph();
        match self.frames.into_iter().next() {
            Some(Frame::Blocks(blocks)) => blocks,
            _ => Vec::new(),
        }
    }
}
