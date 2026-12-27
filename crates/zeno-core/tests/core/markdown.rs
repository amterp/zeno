//! What a message's Markdown becomes: the blocks and runs a shell draws. Cases live in
//! corpus/conformance/markdown.json.

use conformance::{CaseError, Conformance};
use serde_json::{Map, Value, json};
use zeno_core::markdown::{self, Block, Run};

#[test]
fn markdown_conformance() {
    let corpus = Conformance::load("markdown.json");
    let ran = corpus.run(|given| {
        let source = given
            .get("markdown")
            .and_then(Value::as_str)
            .ok_or_else(|| CaseError::new("`markdown` is missing"))?;
        let blocks = markdown::parse(source);
        Ok(match given.get("lines").and_then(Value::as_u64) {
            None => json!({ "blocks": blocks_json(&blocks) }),
            Some(lines) => {
                let lines =
                    usize::try_from(lines).map_err(|_| CaseError::new("`lines` too big"))?;
                let (kept, cut) = markdown::leading(&blocks, lines);
                json!({ "blocks": blocks_json(&kept), "cut": cut })
            }
        })
    });
    assert_eq!(ran, corpus.cases.len());
}

#[test]
fn plain_text_keeps_the_words_and_drops_the_marks() {
    let plain = |source: &str| markdown::plain(&markdown::parse(source));
    assert_eq!(plain("Which **side** of `main`?"), "Which side of main?");
    assert_eq!(plain("# Done\n\nSee [the log](https://example.com)."), "Done\nSee the log.");
    assert_eq!(plain("- one\n- *two*\n\n3. three\n4. four"), "• one\n• two\n3. three\n4. four");
    assert_eq!(plain("```sh\nls\npwd\n```"), "ls\npwd");
    assert_eq!(plain("| a | b |\n|---|---|\n| 1 | **2** |"), "a | b\n1 | 2");
    assert_eq!(plain("one\ntwo\n\n> said\n> > before"), "one\ntwo\nsaid\nbefore");
    assert_eq!(plain("2 * 3 * 4"), "2 * 3 * 4");
    assert_eq!(plain(""), "");
}

/// Each level of a quote or a list is several of the messages it crosses the seam in, and a reader
/// refuses one nested too deep, along with everything sent beside it.
#[test]
fn containers_stop_nesting_at_a_depth_a_reader_takes_and_keep_their_text() {
    fn depth(blocks: &[Block]) -> usize {
        let inner = |block: &Block| match block {
            Block::Quote(blocks) => 1 + depth(blocks),
            Block::List(list) => 1 + list.items.iter().map(|item| depth(item)).max().unwrap_or(0),
            _ => 0,
        };
        blocks.iter().map(inner).max().unwrap_or(0)
    }
    let steps = |mark: &str, count: usize| {
        (0..count)
            .map(|step| format!("{}- step {step}\n", mark.repeat(step)))
            .collect::<Vec<_>>()
            .concat()
    };
    for (source, kept) in [
        (format!("{} deep\n", ">".repeat(60)), vec!["deep".to_string()]),
        (format!("{} deep\n", "> - ".repeat(60)), vec!["deep".to_string()]),
        (steps("  ", 60), (0..60).map(|step| format!("step {step}")).collect()),
        (format!("{} deep\n\nafter\n", ">".repeat(20_000)), vec!["deep".into(), "after".into()]),
    ] {
        let blocks = markdown::parse(&source);
        assert!(depth(&blocks) <= 16, "{} levels", depth(&blocks));
        let text = markdown::plain(&blocks);
        for words in kept {
            assert!(text.contains(&words), "lost {words:?}");
        }
    }
    assert_eq!(depth(&markdown::parse(&steps("  ", 10))), 10, "a list somebody would write");
}

/// A long paragraph with a hard break on every other line, as pasted output can have. Looking for
/// each line's break from the first one took time that grew with the square of the lines.
#[test]
fn a_paragraph_of_many_hard_and_soft_breaks_is_parsed_in_one_pass() {
    let line = "a line of a paragraph that somebody wrapped by hand at some width";
    let source = format!("{line}  \n{line}\n").repeat(60_000);
    let started = std::time::Instant::now();
    let blocks = markdown::parse(&source);
    let took = started.elapsed();
    assert_eq!(blocks.len(), 1);
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");
}

fn blocks_json(blocks: &[Block]) -> Value {
    Value::Array(blocks.iter().map(block_json).collect())
}

fn block_json(block: &Block) -> Value {
    match block {
        Block::Paragraph(runs) => {
            json!({ "paragraph": runs.iter().map(run_json).collect::<Vec<_>>() })
        }
        Block::Quote(blocks) => json!({ "quote": blocks_json(blocks) }),
        Block::Code(code) => json!({ "code": { "language": code.language, "text": code.text } }),
        Block::Table(table) => {
            let cells = |row: &Vec<Vec<Run>>| -> Vec<Value> {
                row.iter().map(|cell| cell.iter().map(run_json).collect()).collect()
            };
            json!({ "table": table.rows.iter().map(cells).collect::<Vec<_>>() })
        }
        Block::List(list) => {
            let items: Vec<Value> = list.items.iter().map(|item| blocks_json(item)).collect();
            let mut fields = Map::new();
            if let Some(start) = list.start {
                fields.insert("start".into(), json!(start));
            }
            fields.insert("items".into(), Value::Array(items));
            json!({ "list": fields })
        }
    }
}

/// A run as the corpus spells it: its text, and only the styles it has.
fn run_json(run: &Run) -> Value {
    let mut fields = Map::new();
    fields.insert("text".into(), json!(run.text));
    for (name, on) in [("emphasis", run.emphasis), ("strong", run.strong), ("code", run.code)] {
        if on {
            fields.insert(name.into(), json!(true));
        }
    }
    if let Some(link) = &run.link {
        fields.insert("link".into(), json!(link));
    }
    Value::Object(fields)
}
