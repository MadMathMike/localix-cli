//! What of a conversation a `claude` is told. One that has seen its start is told what came since;
//! any other is told all of it in one message, the turns before as text it reads (Claude Code takes
//! no turn of the model's from outside), and the newest words as the person's.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use contracts::catalog::ModelEntry;
use contracts::chat::{Message, Request};
use serde_json::{Value, json};

use super::session::Turn;
use crate::request::conversation;

/// What each message is known by: what the model said by its words and its calls' ids, as the
/// conversation may keep a call's arguments otherwise than they came.
pub(crate) fn marks(messages: &[Message]) -> Vec<u64> {
    messages.iter().map(mark).collect()
}

pub(crate) fn mark(message: &Message) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Message::Assistant { text, calls, .. } = message {
        text.as_deref().unwrap_or_default().hash(&mut hasher);
        for call in calls {
            call.id.hash(&mut hasher);
        }
    } else {
        format!("{message:?}").hash(&mut hasher);
    }
    hasher.finish()
}

/// What `request` says after its first `seen` messages, to a `claude` whose calls `pending` wait;
/// `None` where that is not what it waits for.
pub(crate) fn since(
    request: &Request,
    model: &ModelEntry,
    seen: usize,
    pending: &[String],
) -> Option<Turn> {
    let tail = request.conversation.get(seen..)?;
    let anew = |message: &Message| !matches!(message, Message::Assistant { .. });
    if tail.is_empty() || !tail.iter().all(anew) {
        return None;
    }
    let mut turn = Turn::default();
    for (_, block) in blocks(
        &Request {
            conversation: tail,
            ..*request
        },
        model,
    ) {
        if block["type"] == "tool_result" {
            let id = block["tool_use_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            turn.results.push((id, result(&block, &mut turn.said)));
        } else {
            turn.said.push(block);
        }
    }
    // A result for each call that waits, and for no other.
    let answers = |id: &String| turn.results.iter().any(|(of, _)| of == id);
    (turn.results.len() == pending.len() && pending.iter().all(answers)).then_some(turn)
}

/// All of `request`, to a `claude` that has seen none of it.
pub(crate) fn whole(request: &Request, model: &ModelEntry) -> Turn {
    let blocks = blocks(request, model);
    let past =
        |(role, block): &(Role, Value)| *role == Role::Model || block["type"] == "tool_result";
    let split = blocks.iter().rposition(past).map_or(0, |at| at + 1);
    let mut said = vec![];
    if split > 0 {
        let next = match split == blocks.len() {
            true => "Go on from where it leaves off.",
            false => "Go on with what the person says after it.",
        };
        let mut told = Told::default();
        told.text(&format!(
            "<conversation_so_far>\nThe conversation until now, which you had: your turns, the \
             person's and your calls' results. {next}"
        ));
        let mut turn = None;
        for (role, block) in &blocks[..split] {
            if turn.replace(*role) != Some(*role) {
                told.text(match role {
                    Role::Model => "[you]",
                    Role::Person => "[the person, or a call's result]",
                });
            }
            told.block(block);
        }
        told.text("</conversation_so_far>");
        said = told.ended();
    }
    said.extend(blocks.into_iter().skip(split).map(|(_, block)| block));
    Turn {
        results: vec![],
        said,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Model,
    Person,
}

/// The conversation's blocks as the Messages API takes them, each with whose it is; the rules are
/// apart, as `claude` has them.
fn blocks(request: &Request, model: &ModelEntry) -> Vec<(Role, Value)> {
    let (_, turns) = conversation(request, model, &HashSet::new());
    let whose = |mut turn: Value| {
        let role = match turn["role"] == "assistant" {
            true => Role::Model,
            false => Role::Person,
        };
        let blocks = turn["content"].as_array_mut().map(std::mem::take);
        (blocks.into_iter().flatten()).map(move |block| (role, block))
    };
    turns.into_iter().flat_map(whose).collect()
}

/// What a call gave, as an MCP server answers; a PDF, which it cannot hold, goes to `beside`.
fn result(block: &Value, beside: &mut Vec<Value>) -> String {
    let mut content = vec![];
    for part in parts(&block["content"]) {
        match part["type"].as_str() {
            Some("image") => content.push(json!({"type": "image",
                "mimeType": part["source"]["media_type"], "data": part["source"]["data"]})),
            Some("document") => beside.push(part),
            _ => content.push(part),
        }
    }
    let failed = block["is_error"] == true;
    format!(
        r#"{{"content":{},"isError":{failed}}}"#,
        Value::Array(content)
    )
}

/// A result's content, which is a text or blocks, as blocks.
fn parts(content: &Value) -> Vec<Value> {
    let text = || vec![json!({"type": "text", "text": content})];
    content.as_array().cloned().unwrap_or_else(text)
}

/// Past turns told as text, what is seen in them kept in its place.
#[derive(Default)]
struct Told {
    blocks: Vec<Value>,
    text: String,
}

impl Told {
    fn text(&mut self, more: &str) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(more);
    }

    fn block(&mut self, block: &Value) {
        match block["type"].as_str() {
            Some("text") => self.text(block["text"].as_str().unwrap_or_default()),
            Some("tool_use") => {
                self.text(&format!(
                    r#"<tool_call>{{"id":{},"name":{},"input":{}}}</tool_call>"#,
                    block["id"], block["name"], block["input"]
                ));
            }
            Some("tool_result") => {
                self.text(&format!("<tool_result id={}>", block["tool_use_id"]));
                for part in parts(&block["content"]) {
                    self.block(&part);
                }
                self.text("</tool_result>");
            }
            Some("image") => {
                self.flush();
                // Alone, it would be taken for one the person has just attached.
                self.blocks.push(json!({"type": "document",
                    "source": {"type": "content", "content": [block]}}));
            }
            Some("document") => {
                self.flush();
                self.blocks.push(block.clone());
            }
            // A thinking is its own model's, sealed.
            Some(_) | None => {}
        }
    }

    fn flush(&mut self) {
        if !self.text.is_empty() {
            let text = std::mem::take(&mut self.text);
            self.blocks.push(json!({"type": "text", "text": text}));
        }
    }

    fn ended(mut self) -> Vec<Value> {
        self.flush();
        self.blocks
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
