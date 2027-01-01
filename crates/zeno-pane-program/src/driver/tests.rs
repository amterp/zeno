#![expect(clippy::needless_pass_by_value, reason = "a message written in the call reads best")]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use zeno_core::file_ref::FileRef;
use zeno_core::input::Chord;
use zeno_lua::command::Param;
use zeno_lua::declaration::Event;
use zeno_lua::host::FakeClock;
use zeno_lua::pane_code::{CameAt, Ended, Place};
use zeno_rows::{Asked, From, Page, RowsInput};

use super::*;

/// One run, and how often it was woken.
struct Run {
    driver: Driver,
    clock: Arc<FakeClock>,
    woken: Arc<AtomicUsize>,
}

fn param(name: &str, kind: ParamType, default: Option<Json>) -> Param {
    Param {
        name: name.to_string(),
        kind,
        values: Vec::new(),
        required: default.is_some(),
        default,
        help: String::new(),
        repeatable: false,
        variadic: false,
    }
}

fn fruit(content: Content) -> Program {
    let declaration = Declaration {
        fields: vec![
            param("selected", ParamType::String, None),
            param("filter", ParamType::String, Some("".into())),
            param("draft", ParamType::String, Some("".into())),
            param("count", ParamType::Int, Some(0.into())),
            param("follow", ParamType::Bool, None),
        ],
        events: vec![Event {
            name: "eaten".into(),
            fields: vec![param("fruit", ParamType::String, Some("fig".into()))],
        }],
        ..Declaration::plain(content)
    };
    let keys = [("enter", "eat"), ("x", "page_down"), ("ctrl+e", "edit")];
    Program {
        pane_type: "shop.fruit".into(),
        declaration: Arc::new(declaration),
        keys: keys.map(|(chord, name)| (chord.to_string(), name.to_string())).into(),
    }
}

fn fields(fields: Json) -> JsonMap {
    fields.as_object().expect("an object").clone()
}

fn opening(saved: Json, size: Option<Size>) -> Opening {
    Opening {
        pane: "p1".into(),
        machine: Machine { daemon: "d1".into(), name: "laptop".into(), home: "/home/kim".into() },
        args: JsonMap::new(),
        fields: fields(saved),
        focus: None,
        size,
        on_screen: true,
    }
}

const LIMITS: Limits = Limits { fields_bytes: 1000, lists_bytes: 1 << 20 };

impl Run {
    fn of(content: Content, opening: Opening) -> (Run, Vec<String>) {
        Run::within(LIMITS, content, opening)
    }

    fn within(limits: Limits, content: Content, opening: Opening) -> (Run, Vec<String>) {
        let woken = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&woken);
        let wake = Wake(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        let clock = Arc::new(FakeClock::new());
        let time = Arc::clone(&clock) as Arc<dyn Clock>;
        let (driver, dropped) =
            Driver::new(fruit(content), limits, wake, time, zeno_vt::clusters, opening);
        (Run { driver, clock, woken }, dropped)
    }

    /// A pane of 6 rows whose program has read `open`.
    fn opened() -> Run {
        let (mut run, _) =
            Run::of(Content::Rows, opening(json!({}), Some(Size { cols: 20, rows: 6 })));
        assert_eq!(run.hears()[0]["type"], "open");
        run
    }

    /// Everything that the program has to read now.
    fn hears(&mut self) -> Vec<Json> {
        let next = || {
            let line = self.driver.next_line()?;
            self.driver.line_is_written();
            Some(serde_json::from_str(&line).expect("a line is JSON"))
        };
        std::iter::from_fn(next).collect()
    }

    fn says(&mut self, message: Json) {
        assert_eq!(self.driver.read(message.to_string().as_bytes()), Ok(Wants::Nothing));
    }

    /// Answers an ask and those that come of it. Gives what else the program hears.
    fn loads(&mut self, ask: &Json) -> Vec<Json> {
        let mut ask = ask.clone();
        let mut others = Vec::new();
        for _ in 0..4 {
            self.says(answer(&ask));
            let (asks, rest): (Vec<_>, Vec<_>) =
                self.hears().into_iter().partition(|told| told["type"] == "ask");
            others.extend(rest);
            let Some(next) = asks.into_iter().next_back() else { return others };
            ask = next;
        }
        panic!("the list still asks: {ask}");
    }

    fn says_wrong(&mut self, message: Json) -> String {
        self.driver.read(message.to_string().as_bytes()).expect_err("it is not valid")
    }

    /// Drops a file on a row, counted from 0.
    fn takes_a_file_on(&mut self, row: u16) {
        let frame = self.driver.update_pane().and_then(|update| update.frame);
        let size = Size { cols: 20, rows: 6 };
        let dropped = frame.and_then(|frame| {
            frame.dropped(a_file(), frame.under((row, 0), size, zeno_vt::clusters))
        });
        let input = RowsInput::Drop(dropped.expect("the item is there"));
        self.driver.tell(Told::Input(input.into())).expect("the type is right");
    }

    fn presses(&mut self, chord: &str) {
        let key = Chord::parse(chord).expect("a chord").pressed();
        self.driver.tell(Told::Input(RowsInput::Key(key).into())).expect("the type is right");
    }

    /// Sends inputs together, and gives what becomes of them once that is known.
    fn sends(&mut self, inputs: Vec<RowsInput>) -> Arc<Mutex<Option<Ended>>> {
        let ended = Arc::new(Mutex::new(None));
        let over = Arc::clone(&ended);
        for one in Queued::together(inputs, move |how| *over.lock().unwrap() = Some(how)) {
            self.driver.tell(Told::Input(one)).expect("the type is right");
        }
        ended
    }

    /// The text of each row of each part.
    fn shows(&mut self) -> Vec<String> {
        let update = self.driver.update_pane().expect("something changed");
        let rows =
            update.frame.expect("a pane of rows").parts.into_iter().flat_map(|part| part.rows);
        rows.map(|row| {
            let text: String = row.row.spans.iter().map(|span| span.text.as_str()).collect();
            if row.selected { format!("> {text}") } else { text }
        })
        .collect()
    }
}

fn a_file() -> Vec<FileRef> {
    vec![FileRef { daemon: "d9".into(), path: "/srv/a".into(), ..FileRef::default() }]
}

fn list(more: Json) -> Json {
    let mut list = json!({
        "type": "list", "id": "fruit", "source": "s", "selected": "selected", "filter": "filter",
    });
    list.as_object_mut().unwrap().extend(fields(more));
    list
}

fn item(key: impl Into<Json>) -> Json {
    let key = key.into();
    json!({ "key": key, "row": { "spans": [{ "text": key.to_string().replace('"', "") }] } })
}

fn items(keys: &[&str]) -> Vec<Json> {
    keys.iter().map(|key| item(*key)).collect()
}

/// An update that shows a list of these, which Zeno keeps.
fn showing(handled: u64, keys: &[&str]) -> Json {
    json!({
        "type": "update", "handled": handled, "pieces": [list(json!({}))],
        "items": [{ "source": "s", "set": items(keys) }],
    })
}

/// A page of the numbers from `from` that answers an ask, of a list of 1,000.
fn page(ask: &Json, from: usize) -> Json {
    let count = usize::try_from(ask["count"].as_u64().unwrap()).unwrap();
    let keys = from..(from + count).min(1000);
    json!({
        "type": "page", "ask": ask["seq"], "total": 1000, "matching": 1000, "from": from,
        "items": keys.map(|key| item(format!("n{key}"))).collect::<Vec<_>>(),
    })
}

/// The page that an ask is for, of the same list.
fn answer(ask: &Json) -> Json {
    let count = usize::try_from(ask["count"].as_u64().unwrap()).unwrap();
    let from = &ask["from"];
    if let Some(key) = from["around"].as_str() {
        let index: usize = key.trim_start_matches('n').parse().unwrap();
        let mut around = page(ask, index.saturating_sub(count / 2));
        around["at"] = json!({ "index": index, "exact": true });
        around
    } else if let Some(index) = from["index"].as_u64() {
        page(ask, usize::try_from(index).unwrap())
    } else {
        page(ask, 1000 - count)
    }
}

#[test]
fn a_run_opens_with_the_saved_fields_that_still_fit() {
    let saved = json!({ "selected": "fig", "count": "three", "gone": 1 });
    let (mut run, dropped) = Run::of(Content::Rows, opening(saved, None));
    assert_eq!(dropped, ["gone", "count"]);
    let open = &run.hears()[0];
    let wanted = json!({ "selected": "fig", "count": 0, "filter": "", "draft": "" });
    assert_eq!(
        (&open["type"], &open["seq"], &open["fields"]),
        (&json!("open"), &json!(1), &wanted)
    );
    assert_eq!(open["contract"], CONTRACT);
}

#[test]
fn a_row_keeps_its_left_edge_and_can_lose_its_start() {
    let mut run = Run::opened();
    let row = json!({
        "left": [{ "text": "12 " }], "spans": [{ "text": "/home/kim/basket/fruit/figs" }],
        "cut": "start",
    });
    run.says(json!({
        "type": "update", "handled": 1, "pieces": [{ "type": "line", "row": row }],
    }));
    let frame = run.driver.update_pane().unwrap().frame.unwrap();
    let laid = frame.laid_out(Size { cols: 20, rows: 6 }, zeno_vt::clusters);
    assert_eq!(laid.rows[0].text(), "12 …asket/fruit/figs");
}

#[test]
fn zeno_moves_and_filters_a_list_and_tells_the_program() {
    let mut run = Run::opened();
    run.says(showing(1, &["apple", "fig", "pear"]));
    assert_eq!(run.shows(), ["> apple", "fig", "pear"]);
    let heard = run.hears();
    let first = json!({
        "type": "changed", "seq": 2, "fields": { "selected": "apple" }, "focus": "fruit",
    });
    assert_eq!(heard, [first]);

    run.presses("down");
    run.presses("down");
    run.presses("enter");
    run.presses("up");
    assert_eq!(run.shows(), ["apple", "> fig", "pear"]);
    let heard = run.hears();
    let selected: Vec<_> = heard.iter().map(|told| &told["fields"]["selected"]).collect();
    assert_eq!(selected, [&json!("pear"), &Json::Null, &json!("fig")], "neighbors are joined");
    assert_eq!((&heard[1]["type"], &heard[1]["name"]), (&json!("key"), &json!("eat")));

    for chord in ["/", "p", "e"] {
        run.presses(chord);
    }
    assert_eq!(run.shows(), ["> pear"]);
    let filtered = json!({ "filter": "pe", "selected": "pear" });
    assert_eq!(run.hears()[0]["fields"], filtered);
}

#[test]
fn a_field_that_zeno_changed_since_keeps_its_value() {
    let mut run = Run::opened();
    run.says(showing(1, &["apple", "fig", "pear"]));
    run.hears();
    run.presses("down");
    let chooses = |handled: u64| json!({ "type": "update", "handled": handled, "fields": { "selected": "pear", "count": 1 } });
    run.says(chooses(2));
    assert_eq!(run.shows()[1], "> fig", "the program has yet to hear of the move");
    assert_eq!(run.hears()[0]["seq"], 3);
    run.says(chooses(2));
    assert_eq!(run.shows()[1], "> fig", "it had not handled the move");
    run.says(chooses(3));
    assert_eq!(run.shows()[2], "> pear");
    assert_eq!(run.hears(), [] as [Json; 0], "the program knows what it set itself");
}

#[test]
fn an_update_that_is_not_valid_changes_nothing_and_names_the_part() {
    let mut run = Run::opened();
    run.says(showing(1, &["apple", "fig"]));
    let shown = run.shows();
    run.hears();
    let with = |part: &str, value: Json| {
        let mut update = json!({
            "type": "update", "handled": 2, "fields": { "count": 5 }, "title": "Changed",
            "items": [{ "source": "s", "append": items(&["pear"]) }],
        });
        update[part] = value;
        update
    };
    let long = "x".repeat(1000);
    for (part, value, wrong) in [
        ("handled", json!(9), "`handled` is 9, and the last message was 2"),
        ("fields", json!({ "size": 1 }), "the type declares no field `size`"),
        ("fields", json!({ "count": "x" }), "`fields`: `count` takes a whole number"),
        ("fields", json!({ "draft": long }), "`fields`: the pane's fields would be 10"),
        ("focus", json!("vegetables"), "`focus`: there is no list or input `vegetables`"),
        ("act", json!(["down", "dance"]), "`act[1]`: a list has no command `dance`"),
        ("items", json!([{ "source": "t", "set": [] }]), "`items[0].source`: no list has"),
        (
            "items",
            json!([{ "source": "s", "append": items(&["kiwi", "fig"]) }]),
            "`items[0]`: two items have the key \"fig\"",
        ),
        ("items", json!([{ "source": "s", "set": [item(5)] }]), "a list's item does not fit"),
        ("events", json!([{ "name": "sold" }]), "`events[0]`: the type declares no event `sold`"),
        ("answers", json!([{ "call": 1, "result": 1 }]), "`answers[0].call`: no call 1 waits"),
        (
            "pieces",
            json!([{ "type": "line", "row": { "spans": [] } }, list(json!({ "selected": "count2" }))]),
            "`pieces[1].selected`: the type declares no field `count2`",
        ),
        (
            "pieces",
            json!([list(json!({ "filter": "count" }))]),
            "`pieces[0].filter`: the field `count` has to be of type `string`",
        ),
        (
            "pieces",
            json!([list(json!({})), list(json!({ "id": "other", "asks": true }))]),
            "`pieces[1].asks`: another list has this `source`",
        ),
        ("pieces", json!([list(json!({})), list(json!({}))]), "`pieces`: two pieces have the id"),
        (
            "pieces",
            json!([list(json!({ "columns": vec![json!({}); 65] }))]),
            "`pieces[0].columns` has 65, and the most is 64",
        ),
    ] {
        let said = run.says_wrong(with(part, value));
        assert!(said.starts_with(wrong), "{said:?} for {wrong:?}");
        assert!(run.driver.update_pane().is_none(), "{wrong}");
        assert_eq!(run.hears(), [] as [Json; 0], "{wrong}");
    }
    run.presses("down");
    run.presses("up");
    assert_eq!(run.shows(), shown);
    run.says(with("notice", json!("ok")));
    let update = run.driver.update_pane().unwrap();
    assert_eq!((update.title.as_deref(), update.notice.as_deref()), (Some("Changed"), Some("ok")));
    assert_eq!(update.fields.unwrap()["count"], 5);
}

#[test]
fn the_screen_has_one_ask_on_its_way_and_the_newest_waits() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let asks = run.hears();
    let ask = &asks[asks.len() - 1];
    assert_eq!(
        (&ask["type"], &ask["screen"], &ask["filter"]),
        (&json!("ask"), &json!(true), &json!(""))
    );
    run.says(page(ask, 0));
    assert_eq!(run.shows()[0], "> n0");
    run.hears();

    for _ in 0..3 {
        run.presses("x");
    }
    let asks = run.hears();
    let [ask] = asks.iter().filter(|told| told["type"] == "ask").collect::<Vec<_>>()[..] else {
        panic!("{asks:?}");
    };
    for _ in 0..5 {
        run.presses("x");
    }
    assert_eq!(run.hears(), [] as [Json; 0], "the last one has no answer yet");
    let from = usize::try_from(ask["from"]["index"].as_u64().unwrap()).unwrap();
    let mut loading = page(ask, from);
    loading["state"] = "loading".into();
    run.says(loading);
    let newest = run.hears().pop().unwrap();
    let from = usize::try_from(newest["from"]["index"].as_u64().unwrap()).unwrap();
    run.says(page(ask, 0));
    run.says(page(&newest, from));
    assert_eq!(run.hears()[0]["fields"]["selected"], "n48", "eight pages of six down from n0");
    assert!(run.shows().contains(&"> n48".to_string()));
    run.says(page(&newest, from));
    assert!(run.shows().contains(&"> n48".to_string()), "the program may answer again");

    run.driver.tell(Told::Focused).unwrap();
    assert_eq!(run.hears()[0]["reload"], true);
}

#[test]
fn a_page_that_is_not_right_is_said_in_its_list() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let ask = run.hears().pop().unwrap();
    let mut wrong = page(&ask, 0);
    wrong["matching"] = 3.into();
    let said = run.says_wrong(wrong);
    assert!(said.contains("`matching` is 3"), "{said}");
    assert!(run.shows()[0].contains("`matching` is 3"));
    let mut wrong = page(&ask, 0);
    wrong["items"][0]["key"] = 7.into();
    let said = run.says_wrong(wrong);
    assert!(said.contains("`selected` takes a string"), "{said}");
    assert!(run.shows()[0].contains("`selected` takes a string"));
    run.says(page(&ask, 0));
    assert_eq!(run.shows()[0], "> n0");
    let said = run.says_wrong(json!({
        "type": "page", "ask": 90, "total": 0, "matching": 0, "from": 0, "items": [],
    }));
    assert!(said.starts_with("`ask` names message 90"), "{said}");
}

#[test]
fn others_read_a_list_that_asks_beside_the_screen() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let part = run.driver.update_pane().unwrap().frame.unwrap().parts.remove(0);
    let source = part.listed.unwrap().source;
    run.hears();
    let read = |filter: &str| {
        let answered = Arc::new(Mutex::new(None::<Result<Page, String>>));
        let slot = Arc::clone(&answered);
        let asked = Asked { filter: filter.into(), from: From::End, count: 2, ..Asked::default() };
        let ticket = source.page(asked, Box::new(move |page| *slot.lock().unwrap() = Some(page)));
        (answered, ticket)
    };
    let (first, ticket) = read("n1");
    let (second, second_ticket) = read("n2");
    let (third, _third_ticket) = read("n3");
    assert_eq!(run.woken.load(Ordering::Relaxed), 3);
    drop(ticket);
    let asks = run.hears();
    let filters: Vec<_> = asks.iter().map(|ask| &ask["filter"]).collect();
    assert_eq!(filters, ["n2", "n3"], "nobody waits for the first");
    assert_eq!((&asks[0]["screen"], &asks[0]["from"]), (&json!(false), &json!({ "end": true })));
    run.says(page(&asks[0], 998));
    let page_read = second.lock().unwrap().take().unwrap().unwrap();
    assert_eq!((page_read.from, page_read.items.len()), (998, 2));
    assert_eq!(page_read.items[1].to_json(), json!({ "key": "n999", "text": "n999" }));
    drop(second_ticket);
    assert!(first.lock().unwrap().is_none());
    run.driver.end("the program ended");
    assert_eq!(third.lock().unwrap().take(), Some(Err("the program ended".to_string())));
}

#[test]
fn a_call_ends_when_an_update_answers_it_or_the_run_does() {
    let mut run = Run::opened();
    let call = |method: &str| Call {
        method: method.into(),
        args: JsonMap::new(),
        caller: Some("p2".into()),
        through: vec!["p2".into()],
    };
    for (id, method) in [(70, "eat"), (71, "buy"), (72, "sell"), (73, "weigh")] {
        run.driver.tell(Told::Call { id, call: call(method) }).unwrap();
    }
    run.driver.tell(Told::CancelCall { id: 71 }).unwrap();
    assert!(run.driver.has_news());
    let refused = CallEnd::Refused("it was canceled before it began".into());
    let answers = run.driver.update_pane().unwrap().answers;
    assert_eq!(answers, [Answer { id: 71, end: refused }]);

    let heard = run.hears();
    let methods: Vec<_> = heard.iter().map(|told| &told["method"]).collect();
    assert_eq!(methods, ["eat", "sell", "weigh"]);
    assert_eq!(heard[0]["caller"], "p2");
    run.driver.tell(Told::CancelCall { id: 72 }).unwrap();
    assert_eq!(run.hears()[0]["call"], heard[1]["seq"]);
    run.says(json!({
        "type": "update", "handled": 5, "fields": { "count": 2 },
        "events": [{ "name": "eaten", "value": {} }],
        "answers": [{ "call": heard[0]["seq"], "result": { "left": 3 } }],
    }));
    assert!(run.driver.has_news());
    let update = run.driver.update_pane().unwrap();
    assert_eq!(update.answers, [Answer { id: 70, end: CallEnd::Done(json!({ "left": 3 })) }]);
    assert_eq!(update.events[0].value, fields(json!({ "fruit": "fig" })), "with its default");
    assert_eq!(update.fields.unwrap()["count"], 2);

    run.driver.tell(Told::Call { id: 74, call: call("eat") }).unwrap();
    let (fields, _, mut answers) = run.driver.end("the program ended");
    assert_eq!(fields["count"], 2);
    answers.sort_by_key(|answer| answer.id);
    let ends: Vec<_> = answers.into_iter().map(|answer| (answer.id, answer.end)).collect();
    let why = || "the program ended".to_string();
    let wanted = [
        (72, CallEnd::Unknown(why())),
        (73, CallEnd::Unknown(why())),
        (74, CallEnd::Refused(why())),
    ];
    assert_eq!(ends, wanted);
}

#[test]
fn only_the_last_size_waits_and_a_key_waits_with_its_place_in_the_queue() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [
        { "type": "input", "id": "add", "field": "draft" },
    ] }));
    run.hears();
    for cols in [30, 40] {
        run.driver.tell(Told::Resized(Size { cols, rows: 6 })).unwrap();
        run.driver.tell(Told::OnScreen(cols == 30)).unwrap();
    }
    for chord in ["h", "i", "enter", "esc"] {
        run.presses(chord);
    }
    let heard = run.hears();
    let kinds: Vec<_> = heard.iter().map(|told| told["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["resize", "shown", "changed", "submit", "input_canceled"]);
    assert_eq!(heard[0]["size"]["cols"], 40);
    assert_eq!(heard[1]["on_screen"], false);
    assert_eq!(heard[3]["text"], "hi");
}

#[test]
fn a_list_drops_its_oldest_items_and_another_source_starts_at_its_top() {
    let mut run = Run::opened();
    let shows = |source: &str, set: &[&str]| {
        json!({
            "type": "update", "handled": 1,
            "pieces": [list(json!({ "source": source, "max_items": 3 }))],
            "items": [{ "source": source, "set": items(set) }],
        })
    };
    run.says(shows("a", &["a1", "a2", "a3"]));
    run.says(json!({ "type": "update", "handled": 1, "act": ["fruit.bottom"], "items": [
        { "source": "a", "append": items(&["a4"]) },
        { "source": "a", "append": items(&["a5"]) },
    ] }));
    assert_eq!(run.shows(), ["a3", "a4", "> a5"]);
    run.says(shows("b", &["b1", "b2"]));
    assert_eq!(run.shows(), ["> b1", "b2"]);
    let gone = run.says_wrong(
        json!({ "type": "update", "handled": 1, "items": [{ "source": "a", "append": [] }] }),
    );
    assert!(gone.contains("no list has the source `a`"), "{gone}");
}

#[test]
fn rows_that_are_too_much_to_show_leave_the_last_ones() {
    let limits = Limits { lists_bytes: 64 << 20, ..LIMITS };
    let size = Some(Size { cols: 20, rows: 6 });
    let (mut run, _) = Run::within(limits, Content::Rows, opening(json!({}), size));
    run.hears();
    run.says(showing(1, &["fig"]));
    assert_eq!(run.shows(), ["> fig"]);
    let long = "x".repeat(3 << 20);
    let fruit =
        |at: usize| json!({ "key": at.to_string(), "row": { "spans": [{ "text": long }] } });
    let set = |count: usize| {
        let items: Vec<_> = (0..count).map(fruit).collect();
        json!({ "type": "update", "handled": 1, "items": [{ "source": "s", "set": items }] })
    };
    run.says(set(6));
    assert!(run.driver.update_pane().unwrap().frame.is_none(), "18 MiB of rows");
    let wrong = run.driver.wrong_frame().expect("the program hears why");
    assert!(wrong.contains("more than 16 MiB"), "{wrong}");
    run.says(set(5));
    assert_eq!(run.shows().len(), 5);
}

/// As much as the fields of a pane may take by default.
const LONG_FIELDS: Limits = Limits { fields_bytes: 64 << 10, ..LIMITS };

#[test]
fn a_field_that_the_layout_of_a_list_changes_counts_as_it_is_then() {
    let size = Some(Size { cols: 20, rows: 302 });
    let (mut run, _) = Run::within(LONG_FIELDS, Content::Rows, opening(json!({}), size));
    run.hears();
    let first = json!({
        "type": "list", "id": "fruit", "source": "s", "top": "draft", "wrap": true, "height": 2,
    });
    let input = |at| json!({ "type": "input", "id": format!("i{at}"), "field": "draft" });
    let pieces: Vec<_> = std::iter::once(first).chain((0..300).map(input)).collect();
    let row = json!({ "spans": [{ "text": "a" }] });
    let items = json!([{ "key": "x".repeat(60 << 10), "row": row }, { "key": "b", "row": row }]);
    run.says(json!({
        "type": "update", "handled": 1, "fields": { "draft": "b" }, "pieces": pieces,
        "items": [{ "source": "s", "set": items }],
    }));
    let update = run.driver.update_pane().unwrap();
    let top = update.fields.unwrap()["draft"].as_str().map(str::len);
    assert_eq!(top, Some(60 << 10), "both items fit, so the first is at the top");
    assert!(update.frame.is_none(), "300 inputs show it, which is 17 MiB");
    assert!(run.driver.wrong_frame().unwrap().contains("more than 16 MiB"));
}

#[test]
fn a_long_filter_or_key_is_kept_by_no_more_than_64_lists() {
    for field in ["filter", "selected"] {
        let size = Some(Size { cols: 20, rows: 6 });
        let (mut run, _) = Run::within(LONG_FIELDS, Content::Rows, opening(json!({}), size));
        run.hears();
        let list = |at| {
            json!({
                "type": "list", "id": format!("l{at}"), "source": format!("s{at}"), "asks": true,
                field: field,
            })
        };
        let pieces = |count| (0..count).map(list).collect::<Vec<_>>();
        let long = json!({ field: "x".repeat(60 << 10) });
        let wrong = run.says_wrong(json!({
            "type": "update", "handled": 1, "fields": long, "pieces": pieces(65),
        }));
        assert!(wrong.contains("65 lists"), "{wrong}");
        assert_eq!(run.hears(), [] as [Json; 0], "nothing was asked");
        run.says(json!({
            "type": "update", "handled": 1, "fields": long, "pieces": pieces(64),
        }));
        let asks = run.hears().into_iter().filter(|told| told["type"] == "ask").count();
        assert_eq!(asks, 64);
        run.presses("j");
    }
}

#[test]
fn a_shell_has_keys_and_fields_and_no_pieces() {
    let size = Some(Size { cols: 80, rows: 24 });
    let (mut run, _) = Run::of(Content::Shell, opening(json!({}), size));
    assert_eq!(run.hears()[0]["size"], json!({ "cols": 80, "rows": 24 }));
    run.driver
        .tell(Told::Key { chord: "enter".into(), came: CameAt::now(), place: Place::default() })
        .unwrap();
    let key = json!({ "type": "key", "seq": 2, "name": "eat", "chord": "enter" });
    assert_eq!(run.hears(), [key]);
    run.says(json!({ "type": "update", "handled": 2, "fields": { "count": 1 } }));
    assert!(run.driver.update_pane().unwrap().frame.is_none());
    for part in [json!({ "pieces": [] }), json!({ "act": ["down"] }), json!({ "focus": "a" })] {
        let mut update = json!({ "type": "update", "handled": 2 });
        update.as_object_mut().unwrap().extend(fields(part));
        assert_eq!(run.says_wrong(update), NO_ROWS);
    }
}

impl Run {
    /// Has the program ask for something that Zeno is to do.
    fn asks(&mut self, message: Json) -> Work {
        match self.driver.read(message.to_string().as_bytes()) {
            Ok(Wants::Work { id, work }) => {
                assert_eq!(message["id"], id);
                work
            }
            other => panic!("{message} gave {other:?}"),
        }
    }

    /// The one thing that the program has to read.
    fn hears_one(&mut self) -> Json {
        let mut heard = self.hears();
        assert_eq!(heard.len(), 1, "{heard:?}");
        heard.remove(0)
    }
}

fn stat(id: u64) -> Json {
    json!({ "type": "stat", "id": id, "file": { "daemon": "d1", "path": "/a/fig" } })
}

fn nothing() -> Reply {
    Reply::done(JsonMap::new())
}

#[test]
fn a_request_is_answered_once_and_its_number_is_free_when_the_answer_is_read() {
    let mut run = Run::opened();
    run.asks(stat(5));
    assert!(run.says_wrong(stat(5)).contains("the request 5 is not over"));
    run.driver.answer(5, nothing());
    run.driver.answer(5, Reply::failed("late", "it has one"));
    assert!(run.says_wrong(stat(5)).contains("the request 5 is not over"));
    let answer = json!({ "type": "answer", "seq": 2, "id": 5, "ok": true, "result": {} });
    assert_eq!(run.hears(), [answer]);
    run.asks(stat(5));

    run.says(json!({ "type": "stat", "id": 6, "file": "/a/fig" }));
    let answer = run.hears_one();
    assert_eq!((&answer["id"], &answer["reason"]), (&json!(6), &json!("invalid")));
    assert_eq!(answer["error"], "`file` takes an object, and was given a string");

    let canceled = run.driver.read(br#"{"type": "cancel", "id": 5}"#);
    assert_eq!(canceled, Ok(Wants::Cancel { id: 5 }));
    run.driver.answer(5, nothing());
    assert_eq!(run.hears_one()["reason"], "cancelled");
    run.says(json!({ "type": "cancel", "id": 5 }));
    assert_eq!(run.hears(), [] as [Json; 0]);
}

#[test]
fn a_program_that_asks_too_much_is_refused_and_then_not_heard() {
    let mut run = Run::opened();
    for id in 0..256 {
        run.asks(stat(id));
    }
    for id in 256..512 {
        run.says(stat(id));
    }
    assert!(run.says_wrong(stat(512)).contains("512 requests"));
    let heard = run.hears();
    assert_eq!(heard.len(), 256);
    assert!(heard.iter().all(|answer| answer["reason"] == "too_many"));
    run.driver.answer(0, nothing());
    run.asks(stat(512));
}

#[test]
fn the_person_is_asked_only_for_what_they_did() {
    let mut run = Run::opened();
    let asks = |during: u64| json!({ "type": "input", "id": during, "during": during });
    run.says(asks(1));
    let refused = run.hears_one();
    assert_eq!(refused["reason"], "invalid");
    assert!(refused["error"].as_str().unwrap().contains("the message 1 is not one"), "{refused}");
    run.says(json!({ "type": "input", "id": 1 }));
    assert!(run.hears_one()["error"].as_str().unwrap().contains("`during` is missing"));

    run.presses("enter");
    let key = run.hears_one()["seq"].as_u64().unwrap();
    assert!(matches!(run.asks(asks(key)), Work::Ask(_)));
    for _ in 0..1000 {
        run.presses("enter");
        run.hears_one();
    }
    run.driver.answer(key, nothing());
    run.hears_one();
    run.says(asks(key));
    assert_eq!(run.hears_one()["reason"], "invalid", "it was too long ago");
}

#[test]
fn a_call_for_a_call_says_which_panes_wait_for_it() {
    let mut run = Run::opened();
    let through = vec!["p7".to_string()];
    let call = Call { method: "eat".into(), args: JsonMap::new(), caller: None, through };
    run.driver.tell(Told::Call { id: 9, call }).unwrap();
    let seq = &run.hears_one()["seq"];
    let calls = |id: u64, during: Option<&Json>| {
        let mut call = json!({ "type": "call", "id": id, "pane": "p2", "method": "show" });
        if let Some(during) = during {
            call["during"] = during.clone();
        }
        call
    };
    let mut through = |message| match run.asks(message) {
        Work::Call { pane, call, latest: false } => {
            assert_eq!((pane.as_str(), call.caller.as_deref()), ("p2", Some("p1")));
            call.through
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(through(calls(1, Some(seq))), ["p7", "p1"]);
    assert_eq!(through(calls(2, None)), [] as [&str; 0]);
    run.says(calls(3, Some(&json!(1))));
    assert_eq!(run.hears_one()["error"], "`during`: no call 1 waits for an answer");
}

#[test]
fn output_waits_to_be_read_and_comes_before_the_answer() {
    let mut run = Run::opened();
    run.asks(json!({ "type": "spawn", "id": 1, "argv": ["make"] }));
    let batch = |line: &[u8], stream, truncated| SpawnBatch {
        lines: vec![line.to_vec()],
        stream: Some(stream),
        dropped: 0,
        truncated,
    };
    run.driver.lines(1, batch(b"fig", OutputStream::Stdout, false));
    run.driver.lines(1, batch(&[b'a', 0xff], OutputStream::Stderr, true));
    assert!(run.driver.has_lines(1));
    run.driver.answer(1, nothing());
    let heard = run.hears();
    assert!(!run.driver.has_lines(1));
    let schema = crate::schema::Schema::of("ToProgram");
    assert!(heard.iter().all(|message| schema.allows(message)), "{heard:?}");
    assert_eq!(
        heard[..2],
        [
            json!({ "type": "lines", "seq": 2, "id": 1, "stream": "stdout", "lines": ["fig"] }),
            json!({
                "type": "lines", "seq": 3, "id": 1, "stream": "stderr", "lines": ["a\u{fffd}"],
                "truncated": true,
            }),
        ]
    );
    assert_eq!(heard[2]["type"], "answer");
    run.driver.lines(1, batch(b"late", OutputStream::Stdout, false));
    assert_eq!(run.hears(), [] as [Json; 0]);
}

#[test]
fn a_list_is_read_by_the_number_that_opened_it_until_it_is_closed() {
    let mut run = Run::opened();
    let reads = |id: u64| json!({ "type": "read_list", "id": id, "list": 1, "from": { "index": 0 }, "count": 9 });
    run.says(reads(2));
    assert_eq!(run.hears_one()["error"], "`list`: no list 1 is open");
    let opens = json!({ "type": "open_list", "id": 1, "file": { "daemon": "d1", "path": "/a" } });
    run.asks(opens.clone());
    run.driver.list_opened(1);
    run.asks(reads(3));
    run.driver.list_changed(1);
    run.driver.list_changed(1);
    let heard = run.hears();
    let told: Vec<_> = heard.iter().map(|told| (&told["type"], &told["id"])).collect();
    assert_eq!(told, [(&json!("answer"), &json!(1)), (&json!("list_changed"), &json!(1))]);
    assert!(run.says_wrong(opens.clone()).contains("the request 1 is not over"));

    run.driver.list_changed(1);
    let closed = run.driver.read(br#"{"type": "cancel", "id": 1}"#);
    assert_eq!(closed, Ok(Wants::Cancel { id: 1 }));
    run.driver.list_changed(1);
    assert_eq!(run.hears(), [] as [Json; 0]);
    run.says(reads(4));
    assert_eq!(run.hears_one()["reason"], "invalid");
    run.asks(opens);
}

#[test]
fn a_program_hears_of_dropped_files_and_the_item_under_them() {
    let files = json!([{ "daemon": "d9", "machine": "", "path": "/srv/a" }]);
    let mut run = Run::opened();
    run.says(showing(1, &["fig", "plum"]));
    run.takes_a_file_on(1);
    let heard = run.hears().pop().expect("a drop");
    let drop = json!({
        "type": "drop", "seq": heard["seq"], "files": files, "list": "fruit", "item": "plum",
    });
    assert_eq!(heard, drop);

    let (mut shell, _) = Run::of(Content::Shell, opening(json!({}), None));
    shell.hears();
    shell.driver.tell(Told::Drop { files: a_file(), place: Place::default() }).unwrap();
    assert_eq!(shell.hears(), [json!({ "type": "drop", "seq": 2, "files": files })]);
}

#[test]
fn the_person_can_be_asked_about_what_they_dropped() {
    let mut run = Run::opened();
    run.says(showing(1, &["fig", "plum"]));
    run.takes_a_file_on(1);
    let (mut shell, _) = Run::of(Content::Shell, opening(json!({}), None));
    shell.driver.tell(Told::Drop { files: a_file(), place: Place::default() }).unwrap();
    for mut run in [run, shell] {
        let drop = run.hears().pop().unwrap();
        assert_eq!(drop["type"], "drop");
        let asks = json!({
            "type": "confirm", "id": 1, "during": drop["seq"], "title": "Replace it?", "confirm": "Replace",
        });
        assert!(matches!(run.asks(asks), Work::Ask(_)));
    }
}

#[test]
fn a_drop_waits_for_the_list_to_move() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    run.takes_a_file_on(1);
    let heard = run.hears();
    let [ask] = &heard[..] else { panic!("{heard:?}") };
    run.says(page(ask, 982));
    let heard = run.hears();
    assert_eq!((&heard[0]["type"], &heard[1]["type"]), (&json!("changed"), &json!("drop")));
    assert_eq!(heard[1]["item"], "n1", "the one that it was dropped on");
}

#[test]
fn a_program_hears_where_the_rows_of_a_list_put_its_end() {
    let mut run = Run::opened();
    let keys: Vec<String> =
        (1..=9).map(|key| format!("plum {key}, which takes two rows")).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let list =
        json!({ "type": "list", "id": "fruit", "source": "s", "top": "draft", "wrap": true });
    run.says(json!({
        "type": "update", "handled": 1, "pieces": [list],
        "items": [{ "source": "s", "set": items(&keys) }],
    }));
    run.shows();
    run.presses("shift+g");
    let update = run.driver.update_pane().unwrap();
    assert_eq!(update.fields.unwrap()["draft"], keys[6], "three of them fit");
    let heard = run.hears();
    let changed = heard.iter().rev().find(|message| message["type"] == "changed");
    assert_eq!(changed.unwrap()["fields"]["draft"], keys[6]);
}

#[test]
fn a_key_that_the_program_hears_waits_for_the_list_to_move() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let ask = run.hears().pop().unwrap();
    run.says(page(&ask, 0));
    run.hears();

    for chord in ["end", "enter", "up", "enter"] {
        run.presses(chord);
    }
    let asks = run.hears();
    let [ask] = &asks[..] else { panic!("{asks:?}") };
    assert_eq!((&ask["type"], &ask["from"]), (&json!("ask"), &json!({ "end": true })));
    run.says(page(ask, 982));
    let heard = run.hears();
    let heard = heard.iter().filter(|told| told["type"] != "ask");
    let heard: Vec<_> = heard.map(|told| (&told["type"], &told["fields"]["selected"])).collect();
    let (changed, key) = (json!("changed"), json!("key"));
    assert_eq!(
        heard,
        [
            (&changed, &json!("n999")),
            (&key, &Json::Null),
            (&changed, &json!("n998")),
            (&key, &Json::Null),
        ]
    );
}

#[test]
fn an_update_that_handles_many_keys_gives_the_one_that_came_first() {
    let mut run = Run::opened();
    run.says(showing(1, &["fig", "pear"]));
    run.presses("enter");
    let between = Instant::now();
    run.presses("enter");
    let last = run.hears().pop().unwrap()["seq"].clone();
    assert!(run.driver.handled_key().is_none(), "the program has handled none");
    run.says(json!({ "type": "update", "handled": last }));
    let key = run.driver.handled_key().unwrap();
    assert!(key.came < between && between < key.told && key.told <= key.handled, "{key:?}");
    assert!(run.driver.handled_key().is_none(), "a key is given once");
}

#[test]
fn a_key_that_waits_goes_on_when_the_list_fails_and_is_dropped_when_the_pane_closes() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let ask = run.hears().pop().unwrap();
    run.says(page(&ask, 0));
    run.hears();
    let waits = |run: &mut Run| {
        run.presses("end");
        run.presses("enter");
        let asks = run.hears();
        assert!(asks.iter().all(|told| told["type"] == "ask"), "{asks:?}");
        asks
    };
    let ask = waits(&mut run).pop().unwrap();
    run.says(json!({
        "type": "page", "ask": ask["seq"], "state": "failed", "error": "gone", "total": 0,
        "matching": 0, "from": 0, "items": [],
    }));
    assert_eq!(run.hears()[0]["type"], "key");

    run.says(page(&ask, 982));
    run.presses("home");
    let ask = run.hears().pop().unwrap();
    run.says(page(&ask, 0));
    run.hears();
    waits(&mut run);
    run.driver.tell(Told::Closing { restarts: false }).unwrap();
    let heard = run.hears();
    assert_eq!((heard.len(), &heard[0]["type"]), (1, &json!("close")));
}

#[test]
fn an_update_that_is_not_valid_leaves_the_pane_its_items_and_its_saved_focus() {
    let drawn = |more: Json| {
        let mut update = json!({
            "type": "update", "handled": 1,
            "pieces": [list(json!({})), { "type": "input", "id": "add", "field": "draft" }],
            "items": [{ "source": "s", "set": items(&["apple", "fig", "pear"]) }],
        });
        update.as_object_mut().unwrap().extend(fields(more));
        update
    };
    let sold = json!([{ "name": "sold" }]);
    let mut opening = opening(json!({}), Some(Size { cols: 20, rows: 6 }));
    opening.focus = Some("add".into());
    let (mut run, _) = Run::of(Content::Rows, opening);
    run.hears();
    run.says_wrong(drawn(json!({ "events": sold })));
    run.says(drawn(json!({})));
    assert_eq!(run.driver.update_pane().unwrap().focus.as_deref(), Some("add"));

    run.says_wrong(json!({
        "type": "update", "handled": 1, "pieces": [list(json!({ "max_items": 1 }))],
        "events": sold,
    }));
    run.says(json!({
        "type": "update", "handled": 1, "items": [{ "source": "s", "append": items(&["plum"]) }],
    }));
    assert_eq!(run.shows()[..4], ["> apple", "fig", "pear", "plum"]);
}

#[test]
fn a_field_that_a_list_sets_is_held_to_the_limit_too() {
    let long = "x".repeat(1000);
    let mut run = Run::opened();
    let said = run.says_wrong(showing(1, &[&long]));
    assert!(said.starts_with("`fields`: the pane's fields would be 1"), "{said}");

    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let ask = run.hears().pop().unwrap();
    let mut answer = page(&ask, 0);
    answer["items"][0] = item(long.as_str());
    let said = run.says_wrong(answer);
    assert!(said.starts_with("`fields`: the pane's fields would be 1"), "{said}");
    run.says(page(&ask, 0));
    assert_eq!(run.shows()[0], "> n0");
}

#[test]
fn an_empty_list_cannot_take_the_value_of_a_field_that_has_to_have_one() {
    let mut program = fruit(Content::Rows);
    Arc::make_mut(&mut program.declaration).fields[0].required = true;
    let opening = opening(json!({}), Some(Size { cols: 20, rows: 6 }));
    let wake = Wake(Arc::new(|| ()));
    let clock = Arc::new(FakeClock::new());
    let time = Arc::clone(&clock) as Arc<dyn Clock>;
    let (driver, _) = Driver::new(program, LIMITS, wake, time, zeno_vt::clusters, opening);
    let mut run = Run { driver, clock, woken: Arc::default() };
    run.hears();
    let said = run.says_wrong(showing(1, &[]));
    assert!(said.starts_with("`fields.selected` is missing"), "{said}");
    run.says(showing(1, &["fig"]));
    assert_eq!(run.hears()[0]["fields"]["selected"], "fig");
    let empties =
        json!({ "type": "update", "handled": 2, "items": [{ "source": "s", "set": [] }] });
    let said = run.says_wrong(empties);
    assert!(said.starts_with("`fields.selected` is missing"), "{said}");
    assert_eq!(run.shows()[0], "> fig");
}

#[test]
fn a_call_that_was_answered_is_not_canceled() {
    let mut run = Run::opened();
    let call =
        Call { method: "eat".into(), args: JsonMap::new(), caller: None, through: Vec::new() };
    run.driver.tell(Told::Call { id: 7, call }).unwrap();
    let call = run.hears().pop().unwrap();
    run.driver.tell(Told::CancelCall { id: 7 }).unwrap();
    run.says(json!({
        "type": "update", "handled": call["seq"], "answers": [{ "call": call["seq"], "result": 1 }],
    }));
    assert_eq!(run.hears(), [] as [Json; 0]);
}

#[test]
fn nothing_follows_close() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    run.driver.tell(Told::Closing { restarts: true }).unwrap();
    let heard = run.hears();
    assert_eq!(heard.last().unwrap()["type"], "close", "{heard:?}");
}

#[test]
fn a_page_that_begins_past_every_number_is_refused() {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let ask = run.hears().pop().unwrap();
    let mut wrong = page(&ask, 0);
    wrong["from"] = u64::MAX.into();
    let said = run.says_wrong(wrong);
    assert!(said.contains("`matching` is 1000"), "{said}");
}

/// A pane with a list of 1,000 that asks, at its first item, whose program has heard of it all.
fn at_the_first_of_many() -> Run {
    let mut run = Run::opened();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let ask = run.hears().pop().unwrap();
    run.says(page(&ask, 0));
    run.hears();
    run
}

/// A piece to type in.
fn add() -> Json {
    json!({ "type": "input", "id": "add", "field": "draft" })
}

/// An update, sent once the program has read `ask`, that puts the piece to type in below the list.
fn gives_the_keys_to_add(ask: &Json) -> Json {
    json!({
        "type": "update", "handled": ask["seq"], "focus": "add",
        "pieces": [list(json!({ "asks": true })), add()],
    })
}

/// The names of the keys among what the program heard.
fn keys_in(heard: &[Json]) -> Vec<&str> {
    heard.iter().filter_map(|told| told["name"].as_str()).collect()
}

#[test]
fn a_return_sent_with_a_text_that_does_not_fit_is_not_done() {
    let mut run = Run::opened();
    let draft = json!({ "draft": "fig" });
    run.says(json!({ "type": "update", "handled": 1, "fields": draft, "pieces": [add()] }));
    run.hears();
    let enter = Chord::parse("enter").unwrap().pressed();
    let inputs = vec![RowsInput::Paste("x".repeat(1000)), RowsInput::Key(enter)];
    let ended = Arc::new(Mutex::new(None));
    let over = Arc::clone(&ended);
    let sent = Queued::together(inputs, move |how| *over.lock().unwrap() = Some(how));
    let told: Vec<_> = sent.into_iter().map(|one| run.driver.tell(Told::Input(one))).collect();
    assert!(told[0].as_ref().unwrap_err().contains("the pane's fields would be 1"), "{told:?}");
    assert_eq!(run.hears(), [] as [Json; 0]);
    assert_eq!(*ended.lock().unwrap(), Some(Ended::Undone));
}

#[test]
fn a_key_that_waits_keeps_its_meaning_when_another_piece_gets_the_keys() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    run.presses("enter");
    let ask = run.hears().pop().unwrap();
    run.says(gives_the_keys_to_add(&ask));
    run.says(page(&ask, 982));
    let heard = run.hears();
    let told: Vec<_> =
        heard.iter().map(|told| &told["type"]).filter(|kind| *kind != "ask").collect();
    assert_eq!(told, ["changed", "key"], "{heard:?}");
}

#[test]
fn a_key_that_waits_does_not_go_to_a_piece_that_gets_the_keys_later() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    run.presses("enter");
    let enter = RowsInput::Key(Chord::parse("enter").unwrap().pressed());
    let ended = run.sends(vec![enter, RowsInput::Text("fig".into())]);
    let ask = run.hears().pop().unwrap();
    run.says(json!({
        "type": "update", "handled": ask["seq"], "focus": "add",
        "fields": { "draft": "not done yet" }, "pieces": [list(json!({ "asks": true })), add()],
    }));
    run.says(page(&ask, 982));
    let heard = run.hears();
    let told: Vec<_> =
        heard.iter().map(|told| &told["type"]).filter(|kind| *kind != "ask").collect();
    assert_eq!(told, ["changed", "key"], "{heard:?}");
    assert_eq!(*ended.lock().unwrap(), Some(Ended::Dropped));
}

#[test]
fn the_sender_of_a_key_that_waited_hears_what_became_of_it() {
    let enter = || vec![RowsInput::Key(Chord::parse("enter").unwrap().pressed())];
    let what_becomes = |then: &dyn Fn(&mut Run, Json)| {
        let mut run = at_the_first_of_many();
        run.presses("end");
        let first = run.sends(enter());
        let second = run.sends(enter());
        let ask = run.hears().pop().unwrap();
        then(&mut run, ask);
        (*first.lock().unwrap(), *second.lock().unwrap())
    };
    let waited_long = what_becomes(&|run, _| {
        run.clock.advance(Duration::from_secs(2));
        run.presses("ctrl+e");
    });
    assert_eq!(waited_long, (Some(Ended::Dropped), Some(Ended::Dropped)));
    let closed = what_becomes(&|run, _| {
        run.driver.tell(Told::Closing { restarts: false }).unwrap();
    });
    assert_eq!(closed, (Some(Ended::Unread), Some(Ended::Unread)));
    let elsewhere = what_becomes(&|run, ask| run.says(gives_the_keys_to_add(&ask)));
    assert_eq!(elsewhere, (None, Some(Ended::Dropped)));
    let loaded = what_becomes(&|run, ask| {
        run.loads(&ask);
    });
    assert_eq!(loaded, (Some(Ended::Done), Some(Ended::Done)));
}

#[test]
fn a_key_that_never_leaves_for_the_program_is_not_done() {
    let enter = || vec![RowsInput::Key(Chord::parse("enter").unwrap().pressed())];
    let mut run = at_the_first_of_many();
    run.presses("end");
    let waited = run.sends(enter());
    let ask = run.hears().pop().unwrap();
    run.says(page(&ask, 982));
    let at_once = run.sends(enter());
    let is_key = |line: String| line.contains(r#""type":"key""#);
    assert!(std::iter::from_fn(|| run.driver.next_line()).any(is_key));
    assert_eq!(*waited.lock().unwrap(), None, "the pipe to the program may be full");
    run.driver.end("the program stopped");
    let ends = (*waited.lock().unwrap(), *at_once.lock().unwrap());
    assert_eq!(ends, (Some(Ended::Unread), Some(Ended::Unread)));
}

#[test]
fn an_escape_that_waits_is_dropped_with_its_input() {
    let drawn = |pieces| json!({ "type": "update", "handled": 1, "pieces": pieces });
    let fruit = list(json!({ "asks": true }));
    let a_list = json!({ "type": "list", "id": "add", "source": "other" });
    for after in [json!([fruit]), json!([fruit, a_list])] {
        let mut run = at_the_first_of_many();
        run.says(drawn(json!([fruit, add()])));
        let ask = run.hears().pop().unwrap();
        run.loads(&ask);
        run.presses("end");
        run.presses("tab");
        let ended = run.sends(vec![RowsInput::Key(Chord::parse("esc").unwrap().pressed())]);
        let ask = run.hears().into_iter().find(|told| told["type"] == "ask").unwrap();
        run.says(drawn(after));
        assert_eq!(*ended.lock().unwrap(), Some(Ended::Dropped));
        let heard = run.loads(&ask);
        assert!(heard.iter().all(|told| told["type"] != "input_canceled"), "{heard:?}");
    }
}

#[test]
fn a_return_sent_with_a_move_that_is_undone_is_not_done() {
    let mut run = Run::opened();
    let long = "x".repeat(1000);
    run.says(showing(1, &["fig", &long]));
    run.hears();
    let keys = ["down", "enter"].map(|key| RowsInput::Key(Chord::parse(key).unwrap().pressed()));
    let ended = Arc::new(Mutex::new(None));
    let over = Arc::clone(&ended);
    let sent = Queued::together(keys.into(), move |how| *over.lock().unwrap() = Some(how));
    let told: Vec<_> = sent.into_iter().map(|one| run.driver.tell(Told::Input(one))).collect();
    assert!(told[0].is_err(), "the key of the item is more than the fields may take");
    assert_eq!(run.hears(), [] as [Json; 0], "Return was meant for the other item");
    assert_eq!(*ended.lock().unwrap(), Some(Ended::Undone));
}

#[test]
fn keys_that_wait_for_a_list_never_fill_the_pane_s_queue() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    for _ in 0..500 {
        run.presses("enter");
    }
    run.presses("ctrl+e");
    let heard = run.hears();
    assert_eq!(keys_in(&heard), ["edit"], "they stopped waiting, whatever the clock says");
}

#[test]
fn files_dropped_while_a_list_moves_come_whatever_piece_has_the_keys() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    run.takes_a_file_on(1);
    run.takes_a_file_on(2);
    let ask = run.hears().pop().unwrap();
    run.says(gives_the_keys_to_add(&ask));
    let heard = run.loads(&ask);
    let dropped_on: Vec<_> = heard.iter().filter_map(|told| told["item"].as_str()).collect();
    assert_eq!(dropped_on, ["n1", "n2"], "{heard:?}");
}

#[test]
fn a_key_waits_for_a_move_in_a_list_that_loads_again() {
    for (moves, lands_on) in [("end", "n999"), ("down", "n1")] {
        let mut run = at_the_first_of_many();
        run.driver.tell(Told::Focused).unwrap();
        let again = run.hears().pop().unwrap();
        run.says(json!({
            "type": "page", "ask": again["seq"], "state": "loading", "total": 0, "matching": 0,
            "from": 0, "items": [],
        }));
        run.presses(moves);
        run.presses("enter");
        let heard = run.hears();
        assert!(heard.iter().all(|told| told["type"] == "ask"), "{moves}: {heard:?}");
        let heard = run.loads(heard.last().unwrap_or(&again));
        assert_eq!(
            (&heard[0]["fields"]["selected"], &heard[1]["name"]),
            (&json!(lands_on), &json!("eat")),
            "{moves}"
        );
    }
}

#[test]
fn a_move_in_a_list_that_has_yet_to_load_begins_at_the_saved_item() {
    let size = Some(Size { cols: 20, rows: 6 });
    let (mut run, _) = Run::of(Content::Rows, opening(json!({ "selected": "n50" }), size));
    run.hears();
    run.says(json!({ "type": "update", "handled": 1, "pieces": [list(json!({ "asks": true }))] }));
    let ask = run.hears().pop().unwrap();
    run.presses("down");
    run.presses("enter");
    assert_eq!(run.hears(), [] as [Json; 0]);
    let heard = run.loads(&ask);
    assert_eq!(
        (&heard[0]["fields"]["selected"], &heard[1]["name"]),
        (&json!("n51"), &json!("eat"))
    );
}

#[test]
fn a_key_gets_through_when_the_one_before_it_has_waited_long() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    run.presses("enter");
    let ask = run.hears().pop().unwrap();
    run.clock.advance(Duration::from_millis(1_900));
    run.presses("ctrl+e");
    assert_eq!(run.hears(), [] as [Json; 0]);
    run.clock.advance(Duration::from_millis(100));
    run.presses("ctrl+e");
    let heard = run.hears();
    assert_eq!(keys_in(&heard), ["edit"], "those that waited are dropped: {heard:?}");

    run.says(page(&ask, 982));
    let heard = run.hears();
    assert!(heard.iter().all(|told| told["type"] == "ask"), "and so is the move: {heard:?}");
    assert_eq!(run.loads(heard.last().unwrap()), [] as [Json; 0]);
    for chord in ["end", "enter"] {
        run.presses(chord);
    }
    let ask = run.hears().pop().unwrap();
    assert_eq!(run.loads(&ask)[1]["name"], "eat", "the next wait is counted from its own start");
}

#[test]
fn each_key_that_waits_has_its_own_two_seconds() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    run.presses("enter");
    let ask = run.hears().pop().unwrap();
    run.clock.advance(Duration::from_millis(1_900));
    run.presses("home");
    run.presses("enter");
    run.says(page(&ask, 982));
    let heard = run.hears();
    assert_eq!(keys_in(&heard), ["eat"], "{heard:?}");

    run.clock.advance(Duration::from_millis(100));
    run.presses("ctrl+e");
    assert_eq!(run.hears(), [] as [Json; 0], "the second Return has waited for 0.1 seconds");
    let heard = run.loads(heard.last().unwrap());
    assert_eq!(keys_in(&heard), ["eat", "edit"], "{heard:?}");
    assert_eq!(heard[0]["fields"]["selected"], "n0");
}

#[test]
fn a_key_gets_through_a_list_that_is_held_at_its_end() {
    let mut run = Run::opened();
    let follows = list(json!({ "asks": true, "follow": "follow" }));
    run.says(json!({ "type": "update", "handled": 1, "pieces": [follows] }));
    let ask = run.hears().pop().unwrap();
    run.says(page(&ask, 0));
    run.presses("end");
    run.presses("enter");
    run.clock.advance(Duration::from_secs(2));
    run.hears();
    run.presses("ctrl+e");
    let heard = run.hears();
    assert_eq!(keys_in(&heard), ["edit"], "{heard:?}");
}

#[test]
fn a_key_waits_while_the_page_says_that_it_loads() {
    let mut run = at_the_first_of_many();
    run.presses("end");
    run.presses("enter");
    let ask = run.hears().pop().unwrap();
    run.says(json!({
        "type": "page", "ask": ask["seq"], "state": "loading", "total": 0, "matching": 0,
        "from": 0, "items": [],
    }));
    assert_eq!(run.hears(), [] as [Json; 0]);
    run.says(page(&ask, 982));
    let heard = run.hears();
    assert_eq!(
        (&heard[0]["fields"]["selected"], &heard[1]["name"]),
        (&json!("n999"), &json!("eat"))
    );
}

#[test]
fn a_list_that_is_gone_holds_up_no_input() {
    let mut run = at_the_first_of_many();
    for chord in ["end", "enter", "enter"] {
        run.presses(chord);
    }
    let ask = run.hears().pop().unwrap();
    let instead = json!({ "type": "input", "id": "fruit", "field": "draft" });
    run.says(json!({ "type": "update", "handled": ask["seq"], "pieces": [instead] }));
    let heard = run.hears();
    let told: Vec<_> = heard.iter().map(|told| &told["type"]).collect();
    assert_eq!(told, ["key"], "the second was not for the input either");
    run.presses("p");
    assert_eq!(run.hears()[0]["fields"]["draft"], "p");
}

#[test]
fn a_move_cannot_give_a_field_a_value_of_another_type() {
    let mut run = Run::opened();
    run.says(json!({
        "type": "update", "handled": 1, "pieces": [list(json!({}))],
        "items": [{ "source": "s", "set": [item("a"), item(2)] }],
    }));
    run.hears();
    let down = Chord::parse("down").unwrap().pressed();
    let wrong = run.driver.tell(Told::Input(RowsInput::Key(down).into())).unwrap_err();
    assert!(wrong.starts_with("a list's item does not fit its field"), "{wrong}");
    let said = run.says_wrong(json!({ "type": "update", "handled": 2, "act": ["down"] }));
    assert!(said.starts_with("a list's item does not fit its field"), "{said}");
    assert_eq!(run.hears(), [] as [Json; 0]);
}

#[test]
fn an_update_is_taken_whatever_comes_of_the_inputs_that_waited_for_it() {
    let mut run = at_the_first_of_many();
    for chord in ["end", "enter", "/"] {
        run.presses(chord);
    }
    run.driver.tell(Told::Input(RowsInput::Paste("x".repeat(1000)).into())).unwrap();
    let ask = run.hears().pop().unwrap();
    run.says(json!({
        "type": "update", "handled": ask["seq"], "pieces": [list(json!({ "source": "t" }))],
        "items": [{ "source": "t", "set": items(&["fig"]) }],
    }));
    assert!(run.driver.wrong_input().unwrap().contains("the pane's fields would be 1"));
    let heard = run.hears();
    assert_eq!(heard.iter().filter(|told| told["type"] == "key").count(), 1, "{heard:?}");
}
