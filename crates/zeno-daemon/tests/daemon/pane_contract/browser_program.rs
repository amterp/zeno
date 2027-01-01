//! A file browser as a program, in the words of `docs/cli/pane-programs.md` alone.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read, Write};
use std::path::Path;

use serde_json::{Value, json};

type Ended<W> = Box<dyn FnOnce(&mut Browser<W>, &Value)>;

/// Reads what Zeno writes until it is told to close.
pub(super) fn run(from: impl Read, to: impl Write + 'static) {
    let mut browser = Browser {
        to,
        fields: json!({}),
        handled: Value::Null,
        last_id: 0,
        waiting: BTreeMap::new(),
        entries: Value::Null,
        screen: Value::Null,
        shown: Vec::new(),
    };
    for line in BufReader::new(from).lines() {
        let told: Value = serde_json::from_str(&line.unwrap()).unwrap();
        if told["type"] == "close" {
            return;
        }
        browser.hear(&told);
    }
}

struct Browser<W> {
    to: W,
    fields: Value,
    /// The last message of Zeno's.
    handled: Value,
    last_id: u64,
    waiting: BTreeMap<u64, Ended<W>>,
    /// The request that opened the directory.
    entries: Value,
    /// The last ask for the screen.
    screen: Value,
    /// The files that are on the screen.
    shown: Vec<Value>,
}

impl<W: Write + 'static> Browser<W> {
    fn hear(&mut self, told: &Value) {
        self.handled = told["seq"].clone();
        match told["type"].as_str().unwrap() {
            "open" => {
                self.set(&told["fields"]);
                let machine = &told["machine"];
                let home = json!({
                    "daemon": machine["daemon"], "machine": machine["name"], "path": machine["home"],
                });
                let roots = [&self.fields["root"], &told["args"]["root"], &home];
                let root = (*roots.iter().find(|root| !root.is_null()).unwrap()).clone();
                let (selected, filter) = (&self.fields["selected"], &self.fields["filter"]);
                self.go_to(&root, &selected.clone(), &filter.clone(), json!({}));
            }
            "changed" => self.set(&told["fields"]),
            "ask" => self.read(told),
            "list_changed" if told["id"] == self.entries => self.read(&self.screen.clone()),
            "answer" => {
                let ended = self.waiting.remove(&told["id"].as_u64().unwrap());
                if let Some(ended) = ended {
                    ended(self, told);
                }
            }
            "key" if told["name"] == "go_up" => {
                let root = self.fields["root"].clone();
                if let Some(above) = parent(&root) {
                    self.go_to(&above, &root, &json!(""), json!({}));
                }
            }
            "key" if told["name"] == "enter" => self.enter(),
            "call" => self.reveal(told["seq"].clone(), told["args"]["file"].clone()),
            _ => {}
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.to, "{message}").unwrap();
    }

    fn update(&mut self, mut parts: Value) {
        parts["type"] = "update".into();
        parts["handled"] = self.handled.clone();
        self.send(&parts);
    }

    fn request(&mut self, mut request: Value, ended: impl FnOnce(&mut Self, &Value) + 'static) {
        self.last_id += 1;
        request["id"] = self.last_id.into();
        self.waiting.insert(self.last_id, Box::new(ended));
        self.send(&request);
    }

    fn set(&mut self, changed: &Value) {
        for (name, value) in changed.as_object().unwrap() {
            self.fields[name] = value.clone();
        }
        if !changed["selected"].is_null() {
            self.show();
        }
    }

    fn go_to(&mut self, root: &Value, selected: &Value, filter: &Value, mut more: Value) {
        for (name, value) in [("root", root), ("selected", selected), ("filter", filter)] {
            self.fields[name] = value.clone();
            more["fields"][name] = value.clone();
        }
        let path = root["path"].as_str().unwrap();
        let name = Path::new(path).file_name().map_or("/".into(), |name| name.to_string_lossy());
        more["title"] = name.into();
        more["pieces"] = json!([
            { "type": "line", "row": { "spans": [{ "text": path, "bold": true }], "cut": "start" } },
            { "type": "list", "id": "entries", "source": path, "asks": true,
              "selected": "selected", "filter": "filter", "empty": "Nothing here" },
        ]);
        if !self.entries.is_null() {
            self.send(&json!({ "type": "cancel", "id": self.entries }));
        }
        self.request(json!({ "type": "open_list", "file": root }), |_, _| {});
        self.entries = self.last_id.into();
        self.screen = Value::Null;
        self.update(more);
    }

    fn read(&mut self, asked: &Value) {
        if asked["screen"] == true {
            self.screen = asked.clone();
        }
        let mut reads = asked.clone();
        (reads["type"], reads["list"]) = ("read_list".into(), self.entries.clone());
        let (ask, is_for_screen) = (asked["seq"].clone(), asked["screen"] == true);
        reads.as_object_mut().unwrap().retain(|name, _| name != "seq" && name != "source");
        self.request(reads, move |browser, answer| {
            let mut page = answer["result"].clone();
            (page["type"], page["ask"]) = ("page".into(), ask);
            if answer["ok"] == false {
                page = json!({
                    "type": "page", "ask": page["ask"], "state": "failed", "error": answer["error"],
                    "total": 0, "matching": 0, "from": 0, "items": [],
                });
            }
            let items = page["items"].as_array_mut().unwrap();
            if is_for_screen {
                browser.shown = items.iter().map(|item| item["file"].clone()).collect();
            }
            for item in items {
                let mut name = json!({ "text": item["name"] });
                if item["file"]["kind"] == "directory" {
                    name["fg"] = "blue".into();
                }
                let row = json!({ "spans": [name], "file": item["file"] });
                *item = json!({ "key": item["file"], "row": row, "value": item });
            }
            browser.send(&page);
        });
    }

    fn enter(&mut self) {
        let selected = &self.fields["selected"];
        let is_it = |file: &&Value| file["path"] == selected["path"];
        // The file of a directory that the browser left does not say that it is one.
        let file = self.shown.iter().find(is_it).unwrap_or(selected).clone();
        if file["kind"].is_null() {
            return;
        }
        if file["kind"] == "directory" {
            return self.go_to(&file, &Value::Null, &json!(""), json!({}));
        }
        self.update(json!({ "events": [{ "name": "opened", "value": { "file": file } }] }));
        if self.fields["viewer"].is_null() {
            let opens = json!({
                "type": "open_pane", "pane_type": "files.viewer", "args": { "file": file },
                "split": "right",
            });
            self.request(opens, |browser, answer| {
                let viewer = answer["result"]["pane"].clone();
                browser.fields["viewer"] = viewer.clone();
                browser.update(json!({ "fields": { "viewer": viewer } }));
            });
        }
    }

    fn show(&mut self) {
        let (file, viewer) = (&self.fields["selected"], &self.fields["viewer"]);
        if file["kind"] == "file" && !viewer.is_null() {
            let call = json!({
                "type": "call", "pane": viewer, "method": "show", "args": { "file": file },
                "latest": true,
            });
            self.request(call, |_, _| {});
        }
    }

    fn reveal(&mut self, call: Value, mut file: Value) {
        self.request(json!({ "type": "stat", "file": file }), move |browser, answer| {
            let found = &answer["result"];
            if found["exists"] != true {
                let refused = format!("{} is not there", file["path"].as_str().unwrap());
                return browser
                    .update(json!({ "answers": [{ "call": call, "refused": refused }] }));
            }
            let is_directory = found["kind"] == "directory";
            file["kind"] = if is_directory { "directory" } else { "file" }.into();
            let answers = json!({ "answers": [{ "call": call, "result": null }] });
            match parent(&file) {
                Some(above) => browser.go_to(&above, &file, &json!(""), answers),
                None => browser.go_to(&file, &Value::Null, &json!(""), answers),
            }
            browser.show();
        });
    }
}

fn parent(file: &Value) -> Option<Value> {
    let above = Path::new(file["path"].as_str()?).parent()?;
    let mut parent = json!({ "daemon": file["daemon"], "path": above });
    if !file["machine"].is_null() {
        parent["machine"] = file["machine"].clone();
    }
    Some(parent)
}
