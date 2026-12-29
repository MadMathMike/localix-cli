use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use contracts::catalog::Effort;
use contracts::chat::Message;
use contracts::tool::{Input, ToolSpec};
use serde_json::{Value, json};

use super::super::process::Heard;
use super::*;
use crate::testing::selection;

const APP: App = App {
    name: "llx",
    slug: "llx",
    version: "1",
    site: "",
};

/// What every `claude` started was told, one list each.
type Told = Arc<Mutex<Vec<Vec<Value>>>>;

/// A `claude` that says its lines, each held until as many lines were told as it names.
struct Scripted {
    lines: VecDeque<(usize, Value)>,
    told: Told,
    at: usize,
}

impl Wire for Scripted {
    #[expect(
        clippy::unwrap_in_result,
        reason = "a test's fake: a poisoned lock, or a line that is no JSON, fails the test"
    )]
    fn tell(&mut self, line: &str) -> std::io::Result<()> {
        let line = serde_json::from_str(line).unwrap();
        self.told.lock().unwrap()[self.at].push(line);
        Ok(())
    }

    fn hear(&mut self, _: Duration) -> Heard {
        let told = self.told.lock().unwrap()[self.at].len();
        match self.lines.pop_front() {
            Some((after, line)) if told >= after => Heard::Line(line),
            Some((after, _)) => panic!("it waits for line {after}, and was told {told}"),
            None => Heard::Ended,
        }
    }
}

/// A model whose `claude`s each say the next of `scripts`.
fn model(scripts: Vec<Vec<(usize, Value)>>) -> (ChatModel, Told) {
    let told = Told::default();
    let (kept, scripts) = (Arc::clone(&told), Mutex::new(VecDeque::from(scripts)));
    let start = move |_: &Selection| {
        let lines = scripts
            .lock()
            .unwrap()
            .pop_front()
            .expect("one claude too many");
        let mut all = kept.lock().unwrap();
        all.push(vec![]);
        let (told, at) = (Arc::clone(&kept), all.len() - 1);
        Ok(Box::new(Scripted {
            lines: lines.into(),
            told,
            at,
        }) as Box<dyn Wire>)
    };
    let model = ChatModel::over(
        APP,
        selection("m", vec![Effort::Medium], Effort::Medium),
        Box::new(start),
    );
    (model, told)
}

fn signed_in() -> (usize, Value) {
    (
        1,
        json!({"type": "control_response", "response": {"response":
        {"account": {"subscriptionType": "Claude Pro"}}}}),
    )
}

fn event(after: usize, event: &Value) -> (usize, Value) {
    (
        after,
        json!({"type": "stream_event", "parent_tool_use_id": null, "event": event}),
    )
}

fn message(after: usize, blocks: &[Value], stop: &str) -> Vec<(usize, Value)> {
    let mut lines = vec![event(
        after,
        &json!({"type": "message_start",
        "message": {"model": "m", "usage": {"input_tokens": 1, "cache_read_input_tokens": 9}}}),
    )];
    for block in blocks {
        lines.push(event(
            0,
            &json!({"type": "content_block_start", "content_block": block}),
        ));
    }
    lines.push(event(
        0,
        &json!({"type": "message_delta", "delta": {"stop_reason": stop},
        "usage": {"output_tokens": 3}}),
    ));
    lines.push(event(0, &json!({"type": "message_stop"})));
    lines
}

fn answers(after: usize, text: &str) -> Vec<(usize, Value)> {
    let mut lines = message(after, &[json!({"type": "text", "text": text})], "end_turn");
    lines.push((
        0,
        json!({"type": "result", "is_error": false, "result": text}),
    ));
    lines
}

fn call(id: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "mcp__llx__bash", "input": {"command": id}})
}

/// Claude Code asking for the result of call `id`.
fn asks(after: usize, id: &str) -> (usize, Value) {
    (
        after,
        json!({"type": "control_request", "request_id": format!("r-{id}"), "request":
        {"subtype": "mcp_message", "message": {"id": 5, "method": "tools/call",
            "params": {"_meta": {"claudecode/toolUseId": id}}}}}),
    )
}

fn tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "bash".into(),
        description: "Runs.".into(),
        input: Input::Json(json!({"type": "object"})),
    }]
}

fn ask(model: &ChatModel, conversation: &[Message]) -> Result<Completion, ChatError> {
    model.complete(Request {
        tools: &tools(),
        ..Request::of(conversation)
    })
}

fn result(id: &str) -> Message {
    Message::ToolResult {
        id: id.into(),
        content: format!("out of {id}"),
        seen: vec![],
        failed: false,
    }
}

fn opening() -> Vec<Message> {
    vec![
        Message::System("Rules.".into()),
        Message::User("Do it.".into()),
    ]
}

#[test]
fn two_calls_are_answered_one_after_the_other_in_the_claude_that_made_them() {
    let mut script = vec![signed_in()];
    script.extend(message(2, &[call("a"), call("b")], "tool_use"));
    // The first is asked for before the results are there, the second once it has the first's.
    script.push(asks(0, "a"));
    script.push(asks(4, "b"));
    script.extend(answers(5, "Done."));
    let (model, told) = model(vec![script]);
    let mut conversation = opening();
    let first = ask(&model, &conversation).unwrap();
    let names: Vec<_> = first
        .calls
        .iter()
        .map(|c| (c.id.as_str(), c.name.as_str()))
        .collect();
    assert_eq!(names, [("a", "bash"), ("b", "bash")]);
    assert_eq!(
        (first.usage.input_tokens, first.usage.cached_tokens),
        (10, 9)
    );
    conversation.push(first.message());
    conversation.extend([
        result("a"),
        result("b"),
        Message::User("And be brief.".into()),
    ]);
    let last = ask(&model, &conversation).unwrap();
    assert_eq!(last.text.as_deref(), Some("Done."));
    let told = &told.lock().unwrap()[0];
    // What the person said meanwhile goes first, to be read with the results.
    assert_eq!(
        (
            &told[2]["priority"],
            &told[2]["message"]["content"][0]["text"]
        ),
        (&json!("next"), &json!("And be brief."))
    );
    let answered: Vec<_> = told[3..]
        .iter()
        .map(|line| {
            (
                &line["response"]["request_id"],
                &line["response"]["response"]["mcp_response"]["result"]["content"][0]["text"],
            )
        })
        .collect();
    assert_eq!(
        answered,
        [
            (&json!("r-a"), &json!("out of a")),
            (&json!("r-b"), &json!("out of b"))
        ]
    );
}

#[test]
fn a_conversation_gone_on_with_keeps_its_claude_and_a_changed_one_is_told_whole_to_another() {
    let mut first = vec![signed_in()];
    first.extend(answers(2, "One."));
    first.extend(answers(3, "Two."));
    let mut second = vec![signed_in()];
    second.extend(answers(2, "Anew."));
    let (model, told) = model(vec![first, second]);
    let mut conversation = opening();
    conversation.push(ask(&model, &conversation).unwrap().message());
    conversation.push(Message::User("More.".into()));
    assert_eq!(
        ask(&model, &conversation).unwrap().text.as_deref(),
        Some("Two.")
    );
    // The model's words are no longer those it wrote: this `claude` knows another conversation.
    conversation[2] = Message::Assistant {
        text: Some("Uno.".into()),
        calls: vec![],
        carried: vec![],
    };
    ask(&model, &conversation).unwrap();
    let told = told.lock().unwrap();
    assert_eq!(
        told[0][2]["message"]["content"],
        json!([{"type": "text", "text": "More."}])
    );
    assert_eq!(told[0][2]["client_composed"], true, "a / is the person's");
    let whole = &told[1][1]["message"]["content"];
    let past = whole[0]["text"].as_str().unwrap();
    assert!(
        past.contains("Do it.") && past.contains("[you]\nUno."),
        "{past}"
    );
    assert!(!past.contains("More."), "{past}");
    assert_eq!(whole[1]["text"], "More.");
}

#[test]
fn a_copy_of_a_conversation_leaves_the_claude_whose_calls_wait_to_the_one_that_made_them() {
    let mut first = vec![signed_in()];
    first.extend(message(2, &[call("a")], "tool_use"));
    first.push(asks(0, "a"));
    first.extend(answers(3, "Mine."));
    let mut copy = vec![signed_in()];
    copy.extend(answers(2, "The copy's."));
    let (model, _) = model(vec![first, copy]);
    let mut conversation = opening();
    conversation.push(ask(&model, &conversation).unwrap().message());
    let mut other = conversation.clone();
    other.push(Message::User("Your part.".into()));
    assert_eq!(
        ask(&model, &other).unwrap().text.as_deref(),
        Some("The copy's.")
    );
    conversation.push(result("a"));
    assert_eq!(
        ask(&model, &conversation).unwrap().text.as_deref(),
        Some("Mine.")
    );
}

#[test]
fn an_account_with_no_subscription_is_asked_nothing() {
    let key = json!({"type": "control_response", "response": {"response":
        {"account": {"apiKeySource": "ANTHROPIC_API_KEY"}}}});
    let (model, told) = model(vec![vec![(1, key)]]);
    let error = ask(&model, &opening()).unwrap_err().to_string();
    assert!(error.contains("claude auth login"), "{error}");
    assert_eq!(
        told.lock().unwrap()[0].len(),
        1,
        "only who it is signed in as"
    );
}

#[test]
fn a_conversation_past_the_window_is_said_to_be_so_it_can_be_made_less() {
    let long = json!({"type": "result", "is_error": true, "result": "Prompt is too long"});
    let (model, _) = model(vec![vec![signed_in(), (2, long)]]);
    let error = ask(&model, &opening()).unwrap_err();
    assert!(matches!(error, ChatError::TooLong(_)), "{error:?}");
}
