//! Compressed scrollback is the same scrollback: everything a terminal answers is unchanged,
//! and only the memory behind its history is smaller.

use muster_vt::{CompressionStep, Terminal, TerminalOptions};

const ROWS: u32 = 20_000;

/// A terminal holding `ROWS` rows of history under a limit that keeps them all.
fn with_history() -> Terminal {
    let mut terminal = Terminal::with_options(TerminalOptions {
        scrollback_bytes: Some(64 << 20),
        kitty_image_bytes: Some(1 << 20),
        ..TerminalOptions::new(80, 24)
    })
    .expect("libghostty-vt gives us a terminal");
    let lines: Vec<u8> = (0..ROWS).flat_map(|n| format!("line {n}\r\n").into_bytes()).collect();
    terminal.write(&lines);
    terminal
}

/// Steps until the pass is over, and says how many steps were pending.
fn compress(terminal: &mut Terminal) -> usize {
    let mut pending = 0;
    loop {
        match terminal.compress_step() {
            CompressionStep::Pending => pending += 1,
            CompressionStep::Complete => return pending,
            CompressionStep::Unsupported => panic!("every platform Muster's daemon runs on"),
        }
        assert!(pending < 100_000, "a pass over {ROWS} rows ends");
    }
}

#[test]
fn a_pass_compresses_history_and_frees_most_of_its_memory() {
    let mut terminal = with_history();
    let before = terminal.memory_usage();
    assert!(before.compression_supported);
    assert_eq!(before.primary.compressed_pages, 0, "nothing compresses unasked");

    assert!(compress(&mut terminal) > 0, "a history of many pages takes several steps");

    let after = terminal.memory_usage();
    assert_eq!(after.primary.pages, before.primary.pages);
    assert!(after.primary.compressed_pages > 0);
    assert!(
        after.primary.resident_bytes < before.primary.resident_bytes / 2,
        "{} bytes resident before, {} after",
        before.primary.resident_bytes,
        after.primary.resident_bytes
    );
}

#[test]
fn compressed_history_reads_and_replays_as_it_did() {
    let mut terminal = with_history();
    let last = ROWS + 23;
    let (text, replay) = (terminal.screen_text(0, last), terminal.replay());
    let history_rows = terminal.scrollback_rows();
    assert!(text.starts_with("line 0\nline 1\n"));

    compress(&mut terminal);
    assert_eq!(terminal.replay(), replay);
    compress(&mut terminal);
    assert_eq!(terminal.screen_text(0, last), text);
    assert_eq!(terminal.scrollback_rows(), history_rows);
    assert_eq!(terminal.rows_trimmed(), 0);
}

#[test]
fn a_resize_rewraps_compressed_history_as_it_does_raw_history() {
    let mut compressed = with_history();
    let mut raw = with_history();
    compress(&mut compressed);
    for terminal in [&mut compressed, &mut raw] {
        terminal.resize(5, 24, (0, 0)).expect("a resize");
    }
    assert_eq!(compressed.total_rows(), raw.total_rows());
    let last = u32::try_from(raw.total_rows()).expect("rows fit");
    assert_eq!(compressed.screen_text(0, last), raw.screen_text(0, last));
}

#[test]
fn reading_history_restores_it_and_the_next_pass_compresses_it_again() {
    let mut terminal = with_history();
    compress(&mut terminal);
    let compressed = terminal.memory_usage().primary;
    let activity = terminal.compression_activity();

    let _ = terminal.screen_text(0, ROWS);
    let read = terminal.memory_usage().primary;
    assert!(read.compressed_pages < compressed.compressed_pages, "a read restores pages");
    assert_eq!(terminal.compression_activity(), activity, "and the token does not say so");

    compress(&mut terminal);
    assert_eq!(terminal.memory_usage().primary.compressed_pages, compressed.compressed_pages);
}

#[test]
fn the_activity_token_changes_with_new_history_and_not_with_compression() {
    let mut terminal = with_history();
    let written = terminal.compression_activity();
    compress(&mut terminal);
    assert_eq!(terminal.compression_activity(), written);

    let more: Vec<u8> = (0..1_000).flat_map(|n| format!("more {n}\r\n").into_bytes()).collect();
    terminal.write(&more);
    assert_ne!(terminal.compression_activity(), written);
}

#[test]
fn a_pass_leaves_kitty_images_alone() {
    let mut terminal = with_history();
    terminal.write(b"\x1b_Ga=T,f=32,s=1,v=1,i=7,q=2;AAAAAA==\x1b\\");
    let stored = terminal.memory_usage().primary.image_bytes;
    assert!(stored > 0, "the image was stored");

    compress(&mut terminal);
    assert_eq!(terminal.memory_usage().primary.image_bytes, stored);
}
