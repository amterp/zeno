// A file browser for a Zeno pane. Zeno starts one process for each pane, writes messages on its
// stdin and reads them from its stdout (`zeno docs pane-programs`).
//
// It reads directories through Zeno, so it browses any machine that Zeno is attached to.
package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"io"
	"log"
	"os"
	"path"
	"time"
)

// A read that takes longer than this leaves the list saying that it loads, so that Zeno can ask
// for what the person wants by then.
const answersWithin = 50 * time.Millisecond

func main() {
	log.SetFlags(0)
	lines := make(chan []byte)
	go read(os.Stdin, lines)
	out := json.NewEncoder(os.Stdout)
	out.SetEscapeHTML(false)
	b := &browser{out: out, waiting: map[int64]func(Answer){}}
	for {
		select {
		case line, open := <-lines:
			if !open {
				return
			}
			var told Told
			if err := json.Unmarshal(line, &told); err != nil {
				log.Printf("a line from Zeno could not be read: %v", err)
				continue
			}
			if told.Type == "close" {
				return
			}
			b.hear(told)
		case <-b.slow:
			b.sayLoading()
		}
	}
}

// Sends each line of `from`, however long it is.
func read(from io.Reader, to chan<- []byte) {
	lines := bufio.NewReader(from)
	for {
		line, err := lines.ReadBytes('\n')
		if err != nil {
			close(to)
			return
		}
		to <- line
	}
}

// File is a file on one machine.
type File struct {
	Daemon    string `json:"daemon"`
	Machine   string `json:"machine,omitempty"`
	Path      string `json:"path"`
	Kind      string `json:"kind,omitempty"`
	SizeBytes *int64 `json:"size_bytes,omitempty"`
}

func (f File) is(other File) bool {
	return f.Daemon == other.Daemon && f.Path == other.Path
}

// UnmarshalJSON starts from nothing. Go would otherwise decode a field that changed into the file it
// had before, and keep the size of that one when the new one has none.
func (f *File) UnmarshalJSON(given []byte) error {
	type plain File
	var read plain
	if err := json.Unmarshal(given, &read); err != nil {
		return err
	}
	*f = File(read)
	return nil
}

// Fields are the pane's fields, which Zeno keeps.
type Fields struct {
	Root     *File   `json:"root"`
	Filter   string  `json:"filter"`
	Selected *File   `json:"selected"`
	Viewer   *string `json:"viewer"`
}

// Told is a message from Zeno, with the parts that this program uses.
type Told struct {
	Type    string `json:"type"`
	Seq     int64  `json:"seq"`
	Machine struct {
		Daemon string `json:"daemon"`
		Name   string `json:"name"`
		Home   string `json:"home"`
	} `json:"machine"`
	Args struct {
		Root *File `json:"root"`
		File *File `json:"file"`
	} `json:"args"`
	Fields json.RawMessage `json:"fields"`
	Name   string          `json:"name"`
	Ask
	Answer
}

// Ask is what Zeno wants to know of a list.
type Ask struct {
	Source string          `json:"source"`
	Filter string          `json:"filter"`
	Find   string          `json:"find"`
	From   json.RawMessage `json:"from"`
	Count  int             `json:"count"`
	Screen bool            `json:"screen"`
	Reload bool            `json:"reload"`
}

// Answer says how a request ended.
type Answer struct {
	ID     int64           `json:"id"`
	OK     bool            `json:"ok"`
	Result json.RawMessage `json:"result"`
	Reason string          `json:"reason"`
	Error  string          `json:"error"`
}

// Page is some of a list's items. Zeno gives one of its own, and the program passes it on with a
// row for each item.
type Page struct {
	Total    int             `json:"total"`
	Matching int             `json:"matching"`
	From     int             `json:"from"`
	Items    []Item          `json:"items"`
	At       json.RawMessage `json:"at,omitempty"`
	// Empty for a page that is ready.
	State string `json:"-"`
	Error string `json:"-"`
}

// Item is an entry of a directory.
type Item struct {
	Key File `json:"key"`
	Row Row  `json:"row"`
	// What `zeno pane items` prints for it.
	Value json.RawMessage `json:"value"`
}

// UnmarshalJSON reads an entry as `read_list` gives it.
func (i *Item) UnmarshalJSON(given []byte) error {
	var entry struct {
		Name string `json:"name"`
		File File   `json:"file"`
	}
	if err := json.Unmarshal(given, &entry); err != nil {
		return err
	}
	span := Span{Text: entry.Name}
	if entry.File.Kind == "directory" {
		span.Fg = "blue"
	}
	*i = Item{Key: entry.File, Row: Row{Spans: []Span{span}, File: &entry.File}, Value: bytes.Clone(given)}
	return nil
}

// Row is one row of the screen.
type Row struct {
	Spans []Span `json:"spans"`
	Cut   string `json:"cut,omitempty"`
	File  *File  `json:"file,omitempty"`
}

// Span is text in one style.
type Span struct {
	Text string `json:"text"`
	Fg   string `json:"fg,omitempty"`
	Bold bool   `json:"bold,omitempty"`
}

type object map[string]any

type browser struct {
	out    *json.Encoder
	fields Fields
	// The last message from Zeno that was handled.
	handled int64
	lastID  int64
	waiting map[int64]func(Answer)
	// The request that had Zeno open the directory.
	entries int64
	// Zeno is opening a viewer.
	opening bool
	// The last ask for the screen, the request that reads for it, and when that is slow.
	screen  Told
	reading int64
	slow    <-chan time.Time
	shown   Page
}

func (b *browser) hear(told Told) {
	b.handled = told.Seq
	switch told.Type {
	case "open":
		b.open(told)
	case "changed":
		b.set(told.Fields)
	case "ask":
		b.ask(told)
	case "answer":
		ended := b.waiting[told.ID]
		delete(b.waiting, told.ID)
		if ended != nil {
			ended(told.Answer)
		}
	case "list_changed":
		if told.ID == b.entries && b.screen.Seq != 0 {
			b.readScreen()
		}
	case "key":
		switch told.Name {
		case "go_up":
			b.goUp()
		case "enter":
			b.enter()
		}
	case "call":
		b.reveal(told.Seq, *told.Args.File)
	}
}

func (b *browser) send(message object) {
	if err := b.out.Encode(message); err != nil {
		log.Fatalf("Zeno is gone: %v", err)
	}
}

func (b *browser) update(parts object) {
	parts["type"], parts["handled"] = "update", b.handled
	b.send(parts)
}

// request has Zeno do something, and calls `ended` with the answer.
func (b *browser) request(message object, ended func(Answer)) int64 {
	b.lastID++
	message["id"] = b.lastID
	b.waiting[b.lastID] = ended
	b.send(message)
	return b.lastID
}

func (b *browser) open(told Told) {
	b.set(told.Fields)
	root := b.fields.Root
	if root == nil {
		root = told.Args.Root
	}
	if root == nil {
		root = &File{Daemon: told.Machine.Daemon, Machine: told.Machine.Name, Path: told.Machine.Home}
	}
	b.goTo(*root, b.fields.Selected, b.fields.Filter, object{})
}

// set takes the fields that Zeno changed. One that is null is not set any more.
func (b *browser) set(changed json.RawMessage) {
	var before File
	if b.fields.Selected != nil {
		before = *b.fields.Selected
	}
	if err := json.Unmarshal(changed, &b.fields); err != nil {
		log.Printf("the fields could not be read: %v", err)
	}
	if after := b.fields.Selected; after != nil && !after.is(before) {
		b.show(*after, nil)
	}
}

// goTo shows another directory, in one update with `more`.
func (b *browser) goTo(root File, selected *File, filter string, more object) {
	isSame := b.fields.Root != nil && b.entries != 0 && b.fields.Root.is(root)
	b.fields.Root, b.fields.Selected, b.fields.Filter = &root, selected, filter
	more["fields"] = object{"root": root, "selected": selected, "filter": filter}
	more["title"] = path.Base(root.Path)
	more["pieces"] = []object{
		{"type": "line", "row": Row{Spans: []Span{{Text: root.Path, Bold: true}}, Cut: "start"}},
		{"type": "list", "id": "entries", "source": root.Daemon + root.Path, "asks": true,
			"selected": "selected", "filter": "filter", "empty": "Nothing here"},
	}
	if !isSame {
		if b.entries != 0 {
			b.send(object{"type": "cancel", "id": b.entries})
		}
		b.screen, b.reading, b.shown, b.slow = Told{}, 0, Page{}, nil
		b.entries = b.request(object{"type": "open_list", "file": root}, func(Answer) {})
	}
	b.update(more)
}

func (b *browser) goUp() {
	root := *b.fields.Root
	if root.Path == "/" {
		return
	}
	above := File{Daemon: root.Daemon, Machine: root.Machine, Path: path.Dir(root.Path)}
	b.goTo(above, &root, "", object{})
}

// ask answers Zeno with the entries that it needs.
func (b *browser) ask(told Told) {
	if told.Screen {
		b.screen = told
		b.readScreen()
		return
	}
	b.read(told, func(page Page) { b.send(page.answers(told.Seq)) })
}

func (b *browser) readScreen() {
	if b.slow == nil {
		b.slow = time.After(answersWithin)
	}
	asked := b.screen
	var reading int64
	reading = b.read(asked, func(page Page) {
		// A newer read took the place of this one, or the list shows another directory.
		if reading != b.reading {
			return
		}
		b.slow, b.shown = nil, page
		b.send(page.answers(asked.Seq))
	})
	b.reading = reading
}

// read has Zeno read the entries for an ask.
func (b *browser) read(asked Told, done func(Page)) int64 {
	request := object{"type": "read_list", "list": b.entries, "filter": asked.Filter, "find": asked.Find,
		"from": asked.From, "count": asked.Count, "screen": asked.Screen, "reload": asked.Reload}
	return b.request(request, func(answer Answer) {
		if !answer.OK {
			done(Page{State: "failed", Error: answer.Error})
			return
		}
		var page Page
		if err := json.Unmarshal(answer.Result, &page); err != nil {
			log.Printf("the entries could not be read: %v", err)
		}
		done(page)
	})
}

// answers is the message that gives the page to Zeno.
func (p Page) answers(ask int64) object {
	if p.Items == nil {
		p.Items = []Item{}
	}
	page := object{"type": "page", "ask": ask, "total": p.Total, "matching": p.Matching, "from": p.From,
		"items": p.Items}
	if p.State != "" {
		page["state"] = p.State
	}
	if p.Error != "" {
		page["error"] = p.Error
	}
	if p.At != nil {
		page["at"] = p.At
	}
	return page
}

// entry is the file as the list has it. One that the program selected by its path may not say
// what kind of file it is.
func (p Page) entry(file File) File {
	for _, item := range p.Items {
		if item.Key.is(file) {
			return item.Key
		}
	}
	return file
}

// sayLoading keeps the last entries on screen while the next are read.
func (b *browser) sayLoading() {
	b.slow = nil
	last := b.shown
	last.Items = last.Items[:min(len(last.Items), b.screen.Count)]
	last.State, last.Error = "loading", ""
	b.send(last.answers(b.screen.Seq))
}

// enter goes into the selected directory, or shows the selected file beside the browser.
func (b *browser) enter() {
	if b.fields.Selected == nil {
		return
	}
	file := b.shown.entry(*b.fields.Selected)
	switch file.Kind {
	case "":
		return
	case "directory":
		b.goTo(file, nil, "", object{})
		return
	}
	b.update(object{"events": []object{{"name": "opened", "value": object{"file": file}}}})
	b.show(file, func() { b.openViewer(file) })
}

// openViewer shows a file in a new viewer. The file is then the one that is selected by the time the
// viewer is there.
func (b *browser) openViewer(file File) {
	if b.opening || b.fields.Viewer != nil {
		return
	}
	b.opening = true
	viewer := object{"type": "open_pane", "pane_type": "files.viewer", "args": object{"file": file}, "split": "right"}
	b.request(viewer, func(answer Answer) {
		b.opening = false
		if !answer.OK {
			b.update(object{"notice": answer.Error})
			return
		}
		var made struct{ Pane string }
		_ = json.Unmarshal(answer.Result, &made)
		b.fields.Viewer = &made.Pane
		b.update(object{"fields": object{"viewer": made.Pane}})
		if now := b.fields.Selected; now != nil && !now.is(file) {
			b.show(b.shown.entry(*now), nil)
		}
	})
}

// show has the viewer show a file. `gone` is called when there is no viewer.
func (b *browser) show(file File, gone func()) {
	if b.fields.Viewer == nil {
		if gone != nil {
			gone()
		}
		return
	}
	if file.Kind != "file" {
		return
	}
	viewer := *b.fields.Viewer
	call := object{"type": "call", "pane": viewer, "method": "show", "args": object{"file": file}, "latest": true}
	b.request(call, func(answer Answer) {
		if answer.Reason != "no_pane" {
			return
		}
		if b.fields.Viewer != nil && *b.fields.Viewer == viewer {
			b.fields.Viewer = nil
			b.update(object{"fields": object{"viewer": nil}})
		}
		if gone != nil {
			gone()
		}
	})
}

// reveal answers the call of the method that goes to a file.
func (b *browser) reveal(call int64, file File) {
	refuse := func(why string) {
		b.update(object{"answers": []object{{"call": call, "refused": why}}})
	}
	b.request(object{"type": "stat", "file": file}, func(answer Answer) {
		var found struct {
			Exists bool
			Kind   string
		}
		_ = json.Unmarshal(answer.Result, &found)
		if !answer.OK {
			refuse(file.Path + ": " + answer.Error)
			return
		}
		if !found.Exists {
			refuse(file.Path + " is not there")
			return
		}
		file.Kind = "file"
		if found.Kind == "directory" {
			file.Kind = "directory"
		}
		answers := object{"answers": []object{{"call": call, "result": nil}}}
		if file.Path == "/" {
			b.goTo(file, nil, "", answers)
			return
		}
		above := File{Daemon: file.Daemon, Machine: file.Machine, Path: path.Dir(file.Path)}
		b.goTo(above, &file, "", answers)
		b.show(file, nil)
	})
}
