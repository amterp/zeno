---
name: zeno
description: Use when working in a Zeno pane ($ZENO_PANE is set) and you want to start another agent or hand it work, see what other agents are doing, message an agent or the person, show a document, diagram or web page beside your pane, or be woken later.
---

# Zeno

Zeno is a workspace for AI coding agents: panes in a window, each agent's state at a glance, and
agents on this machine and over SSH side by side. Its `zeno` command drives all of it from any
pane.

The reference ships inside `zeno`, so it describes the version installed here. Where it and this
file or your memory disagree, the reference is right.

- `zeno docs` lists the topics.
- `zeno docs agents` and `zeno docs msg`: read both before you start or message an agent.
- For `pane compact`, per-pane thresholds (`pane compaction`), and the compaction nudge
  (`nudge_at`, formerly `compact_nudge_at`), see `zeno docs agents` and `zeno docs harnesses`.
- `zeno docs canvas` covers showing a document or web page in a pane.
- `zeno docs schedule` covers running a command later, or being woken at a set time.
