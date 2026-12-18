//! `zeno.json`: JSON text from a plugin's values and back, by the rules every other value that
//! leaves Lua follows.

use serde_json::json;
use zeno_lua::runtime::{Call, Caller, Eval, Outcome, Ran};

use crate::bench::Bench;

fn run(source: &str) -> Outcome {
    let mut bench = Bench::new();
    bench.pane("otter");
    let eval = Eval {
        source: source.to_string(),
        chunk_name: "script.lua".to_string(),
        call: Call::from(Caller::Cli),
    };
    match bench.runtime.start_eval(&eval) {
        Ran::Done(outcome) => outcome,
        other => panic!("the script did not finish: {other:?}"),
    }
}

fn returned(source: &str) -> serde_json::Value {
    let outcome = run(source);
    assert_eq!(outcome.exit, 0, "{outcome:?}");
    outcome.json.expect("a returned value")
}

fn raised(source: &str) -> String {
    let outcome = run(source);
    assert_eq!(outcome.exit, 1, "{outcome:?}");
    outcome.stderr
}

#[test]
fn values_encode_as_the_json_they_look_like_with_sorted_keys() {
    let text = returned(
        "return zeno.json.encode({ name = 'otter', count = 2, ratio = 0.5, on = true, whole = 1.0, \
         list = { 1, 'two', zeno.null }, none = zeno.array{}, empty = {}, \
         nested = { inner = { deep = { math.maxinteger } } } })",
    );
    assert_eq!(
        text,
        json!(
            r#"{"count":2,"empty":{},"list":[1,"two",null],"name":"otter","nested":{"inner":{"deep":[9223372036854775807]}},"none":[],"on":true,"ratio":0.5,"whole":1.0}"#
        )
    );
    assert_eq!(returned("return zeno.json.encode(nil)"), json!("null"));
    assert_eq!(returned("return zeno.json.encode(zeno.null)"), json!("null"));
    assert_eq!(returned("return zeno.json.encode('say \"hi\"\\n')"), json!(r#""say \"hi\"\n""#));
}

#[test]
fn decoded_text_reads_as_lua_and_encodes_back_the_same() {
    let text =
        r#"{"a":[1,2.5,"x",false,null,[]],"b":{"c":{"d":[{"e":-9223372036854775808}]}},"n":{}}"#;
    let source = format!(
        "local value = assert(zeno.json.decode([==[{text}]==]))
         assert(math.type(value.a[1]) == 'integer' and math.type(value.a[2]) == 'float')
         assert(#value.a == 6 and value.a[5] == zeno.null and #value.a[6] == 0)
         assert(value.b.c.d[1].e == math.mininteger)
         return zeno.json.encode(value)"
    );
    assert_eq!(returned(&source), json!(text));
}

#[test]
fn nulls_decode_as_the_other_values_do_and_a_lone_null_is_not_nil() {
    let decoded = returned(
        "local object = zeno.json.decode('{\"gone\": null, \"kept\": 1}')
         local lone, err = zeno.json.decode('null')
         return { gone = object.gone == nil, kept = object.kept, lone = lone == zeno.null, err = err == nil }",
    );
    assert_eq!(decoded, json!({ "gone": true, "kept": 1, "lone": true, "err": true }));
}

#[test]
fn text_that_is_not_json_returns_nil_and_where_it_went_wrong() {
    let decoded = returned(
        "local results = {}
         for _, text in ipairs({ '{', '[1,]', '', 'nope', '{\"a\":1} trailing', '\\255' }) do
           local value, err = zeno.json.decode(text)
           assert(value == nil, text)
           results[#results + 1] = err
         end
         return results",
    );
    let reasons = decoded.as_array().unwrap();
    assert_eq!(reasons.len(), 6);
    for reason in reasons {
        let reason = reason.as_str().unwrap();
        assert!(
            reason.starts_with("invalid JSON: ") && reason.contains("line 1 column"),
            "{reason}"
        );
    }
    assert!(
        raised("zeno.json.decode(42)").contains("zeno.json.decode: expected a string, got integer")
    );
    assert!(raised("zeno.json.decode()").contains("expected a string, got nil"));
}

#[test]
fn a_value_json_cannot_hold_raises_and_says_what_it_held() {
    for (value, says) in [
        ("{ f = print }", "the value holds a function value"),
        ("(function() local t = {} t.me = t return t end)()", "holding itself"),
        ("{ 1, 2, x = 3 }", "both a list and a set of named fields"),
        ("{ [true] = 1 }", "a table key that is a boolean"),
        ("{ n = 0/0 }", "not a number JSON can hold"),
        ("{ n = math.huge }", "not a number JSON can hold"),
        ("'\\255'", "a string that is not UTF-8"),
    ] {
        let stderr = raised(&format!("zeno.json.encode({value})"));
        assert!(
            stderr.contains("zeno.json.encode: ") && stderr.contains(says),
            "{value}: {stderr}"
        );
    }
}

#[test]
fn a_record_read_from_zeno_encodes_as_its_fields() {
    let decoded = returned(
        "local pane = zeno.json.decode(zeno.json.encode(zeno.pane('otter')))
         return { callsign = pane.callsign, plugin = zeno.json.decode(zeno.json.encode(zeno.plugin)).name }",
    );
    assert_eq!(decoded["callsign"], json!("otter"));
    assert!(decoded["plugin"].is_string());
}

#[test]
fn numbers_decode_to_the_value_they_were_encoded_from() {
    let decoded = returned(
        "local float = 10198149225210.873
         local again = zeno.json.decode(zeno.json.encode({ float }))[1]
         local thousand = zeno.json.decode('1e3')
         local past = zeno.json.decode('9223372036854775808')
         return { same = again == float, thousand = math.type(thousand), past = math.type(past) }",
    );
    assert_eq!(decoded, json!({ "same": true, "thousand": "float", "past": "float" }));
}

#[test]
fn text_that_decodes_past_the_memory_limit_raises_as_lua_runs_out() {
    let stderr = raised(
        "local text = '[' .. string.rep('0,', 3000000) .. '0]'
         zeno.json.decode(text)",
    );
    assert!(stderr.contains("memory"), "{stderr}");
}
