# Native overlays

Run `zeno ui overlay KEY --file overlay.json --json` to publish a card. Keep the command running
while you want the card. Press Ctrl-C to withdraw it. The daemon also withdraws it if the
publishing process disconnects.

Use a spec like this to put a progress card in a window:

```json
{
  "window": "window-1",
  "at": {"role": "window", "position": "top_right", "inset_pt": 16},
  "card": {"title": "Tests passed", "body": {"markdown": "**14** tests passed."}, "tone": "success"},
  "ttl_ms": 3500
}
```

Use `zeno window --json` to find window, tab, pane and daemon IDs. To attach to a pane header, use
`"at": {"role": "pane.header", "daemon": "...", "pane": "...", "side": "above"}`. To point at a message,
name a window or tab and use `"at": {"role": "message", "daemon": "...", "group": "...", "number": 4}`: the
card goes beside the message's banner, its line in a conversation on screen, or its group's card in the
sidebar. A workstation daemon
can address windows and tabs. Over SSH, or before a local app or saved workspace identifies the
daemon as a workstation, it accepts only its own pane targets.

The first JSON line contains `key`, `generation` and `handle`. Subsequent lines carry feedback
such as `visible`, `suspended`, `button`, `dismissed` or `ended`. The command flushes each line as
it arrives and exits when the card expires, is dismissed or otherwise ends. Two publishing
commands can use the same key because each owns its own connection.

A script on the workstation can press a button on a live generation. Share the response handle
only with a process you want to give that ability.

```sh
zeno ui respond HANDLE GENERATION BUTTON
```

`BUTTON` is the ID in `card.actions`. Feedback reports `origin: "script"`. A person pressing
the same button produces `origin: "window"`.
