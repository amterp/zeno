//! What a plugin asks of the person in Muster's banner, and how the answer comes back
//! (`docs/contracts.md`, section 5.9).

use crate::harness::{SAID, passes};

/// Raises a banner about a pane whose `model` fact becomes `ask`, and says what it hears back. A
/// `model` of `raise` has its listener fail, and `forget` forgets the banner's operation.
const ASKS: &str = "muster.on('pane.facts', function(ev)
    local pane = muster.pane(ev.pane)
    if pane.facts.model == 'forget' then return muster.forget('over:' .. ev.pane) end
    if pane.facts.model ~= 'ask' then return end
    ui.banner{ operation = 'over:' .. ev.pane, about = pane, body = 'Over its limit.',
               options = { 'Close it', 'Raise the limit' }, recommended = 'Close it',
               data = { limit = 3 } }
  end)
  muster.on('banner.answered', function(ev)
    local pane = muster.pane(ev.pane)
    if pane.facts.model == 'raise' then error('asked to fail') end
    muster.emit('test', 'answered', {
      operation = ev.operation, pane = ev.pane, data = ev.data, answer = ev.answer,
      reply = ev.reply, group = ev.group, question = ev.question, entry = ev.entry,
    })
  end)";

fn asks(case: &str) {
    passes(ASKS, &format!("{SAID}\n{case}"));
}

#[test]
fn a_banner_is_a_post_to_the_person_and_its_answer_comes_back_with_its_data() {
    asks(
        "t.case('answered', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.expect_intent{ intent = 'post', to = { '@human' }, pane = otter, operation = op,
                            options = { 'Close it', 'Raise the limit' }, recommended = 'Close it' }
           t.finish(op, 'done')
           t.answer_banner(op, { answer = 'Close it' })
           t.eq(said(), { { 'answered', { operation = op, pane = otter.id, data = { limit = 3 },
                                          answer = 'Close it', group = 'banners', question = 1,
                                          entry = 2 } } })
         end)",
    );
}

#[test]
fn a_reply_typed_to_a_banner_comes_back_as_its_reply() {
    asks(
        "t.case('answered in words', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.answer_banner(op, { reply = 'Give it an hour.' })
           t.eq(said(), { { 'answered', { operation = op, pane = otter.id, data = { limit = 3 },
                                          reply = 'Give it an hour.', group = 'banners',
                                          question = 1, entry = 2 } } })
         end)",
    );
}

/// The group's home keeps the operation and the data in the banner's entry, so they come back
/// when the runtime remembers nothing of the operation.
#[test]
fn an_answer_carries_its_data_after_the_operation_was_forgotten() {
    asks(
        "t.case('forgotten', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.finish(op, 'done')
           t.facts(otter, { model = 'forget' })
           t.facts(otter, { model = 'kept' })
           t.answer_banner(op, { answer = 'Raise the limit' })
           t.eq(said()[1][2].data, { limit = 3 })
         end)",
    );
}

#[test]
fn an_answer_is_told_again_after_a_reload_until_its_listener_runs_without_an_error() {
    asks(
        "t.case('told again', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.facts(otter, { model = 'raise' })
           t.answer_banner(op, { answer = 'Close it' })
           t.eq(said(), {})
           t.facts(otter, { model = 'kept' })
           t.reload()
           t.eq(#said(), 1)
           t.reload()
           t.handoff()
           t.eq(said(), {})
         end)",
    );
}

#[test]
fn an_answer_waits_while_the_plugin_is_turned_off_for_the_pane() {
    asks(
        "t.case('waits', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.pane_config(otter, { enabled = false })
           t.answer_banner(op, { answer = 'Close it' })
           t.eq(said(), {})
           t.pane_config(otter, { enabled = true })
           t.eq(#said(), 1)
           t.pane_config(otter, { enabled = false })
           t.pane_config(otter, { enabled = true })
           t.eq(said(), {})
         end)",
    );
}

#[test]
fn a_banner_takes_no_recipient_and_recommends_only_what_it_offers() {
    passes(
        "muster.on('pane.facts', function(ev)
           local to = pcall(ui.banner, { body = 'b', to = 'otter' })
           local recommended = pcall(ui.banner, { body = 'b', options = { 'a' }, recommended = 'c' })
           muster.emit('test', 'raised', { to = to, recommended = recommended })
         end)",
        &format!(
            "{SAID}
             t.case('refused', function()
               t.facts(t.pane{{ callsign = 'otter' }}, {{}})
               t.eq(said(), {{ {{ 'raised', {{ to = false, recommended = false }} }} }})
               t.expect_no_intent()
             end)"
        ),
    );
}
