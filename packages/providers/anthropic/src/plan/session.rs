//! A conversation with one `claude`: the handshake that offers it the app's tools, then a turn at a
//! time, each until the model answers or calls. A call waits in `claude` (as a call to an MCP server
//! that has not answered) until the next turn brings its result.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use contracts::chat::ChatError;
use contracts::tool::ToolSpec;
use provider_kit::App;
use provider_kit::http::SILENCE;
use provider_kit::reading::Reading;
use provider_kit::waiting::Wait;
use serde_json::Value;

use super::process::{Heard, Wire};
use crate::stream::Whole;

/// The server the app's tools are offered as, and what Claude Code puts before their names for it.
const SERVER: &str = "llx";
const PREFIX: &str = "mcp__llx__";
/// How often it is asked whether the answer is still wanted.
const LOOK: Duration = Duration::from_millis(50);

/// What a turn tells the model: its calls' results, by their ids, each the JSON text an MCP server
/// answers with, and what the person said since.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Turn {
    pub(crate) results: Vec<(String, String)>,
    pub(crate) said: Vec<Value>,
}

pub(crate) struct Session {
    wire: Box<dyn Wire>,
    /// What an MCP server says of itself, and of its tools.
    server: String,
    tools: String,
    /// The plan, once it has said it.
    plan: Option<String>,
    /// The calls that wait for their result, by the call's id: the request to answer, and the id of
    /// the message in it.
    waiting: Vec<(String, (Value, Value))>,
    /// The results of calls it has not asked for yet: it asks for one at a time.
    results: Vec<(String, String)>,
}

impl Session {
    /// `wire` told the `rules` and the `tools`; its answer is read with the first turn.
    pub(crate) fn open(
        wire: Box<dyn Wire>,
        app: App,
        rules: &str,
        tools: &[ToolSpec],
    ) -> Result<Self, ChatError> {
        // Its lines are written as text, whose shape is fixed: a tree built for each is not small.
        let mut listed = String::new();
        for tool in tools {
            let comma = if listed.is_empty() { "" } else { "," };
            let _ = write!(
                listed,
                r#"{comma}{{"name":{},"description":{},"inputSchema":{},"_meta":{{"anthropic/alwaysLoad":true,"anthropic/maxResultSizeChars":500000}}}}"#,
                Value::from(tool.name.as_str()),
                Value::from(tool.description.as_str()),
                tool.input.schema(),
            );
        }
        let tools = format!(r#"{{"tools":[{listed}]}}"#);
        let server = format!(
            r#"{{"protocolVersion":"2025-11-25","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"{SERVER}","version":"{}"}}}}"#,
            app.version
        );
        let note = Value::from(format!(
            "You are running in {} through Claude Code. Where its rules below name a tool, it is \
             `{PREFIX}` and that name.\n\n{rules}",
            app.name
        ));
        let hello = format!(
            r#"{{"type":"control_request","request_id":"1","request":{{"subtype":"initialize","skills":[],"sdkMcpServers":["{SERVER}"],"sdkMcpServerManifests":{{"{SERVER}":{{"initializeResult":{server},"toolsListResult":{tools}}}}},"appendSystemPrompt":{note}}}}}"#
        );
        let mut session = Self {
            wire,
            server,
            tools,
            plan: None,
            waiting: vec![],
            results: vec![],
        };
        session.tell(&hello)?;
        Ok(session)
    }

    /// The plan it is signed in to; anything else it could spend is refused before it is asked.
    pub(crate) fn plan(&mut self, wait: Wait<'_>) -> Result<String, ChatError> {
        while self.plan.is_none() {
            let line = self.hear(wait)?;
            if line["type"] != "control_response" {
                continue;
            }
            let account = &line["response"]["response"]["account"];
            let plan = account["subscriptionType"].as_str().ok_or_else(|| {
                ChatError::Unavailable(
                    "Claude Code is not signed in to a Claude subscription: run `claude auth login` \
                     in a terminal, then choose it again in /login"
                        .into(),
                )
            })?;
            self.plan = Some(plan.to_string());
        }
        Ok(self.plan.clone().unwrap_or_default())
    }

    /// Tell it `turn`; the message the model answers with, as the Messages API sends one whole, its
    /// words handed to `reading` as they come.
    pub(crate) fn turn(
        &mut self,
        turn: Turn,
        wait: Wait<'_>,
        reading: &mut Reading<'_>,
    ) -> Result<Value, ChatError> {
        self.plan(wait)?;
        // Before the results: they set the model going, and it reads what waits then.
        if !turn.said.is_empty() {
            let next = match turn.results.is_empty() {
                true => "",
                false => r#""priority":"next","#,
            };
            // `client_composed`: words that begin with `/` are the person's, not a command.
            let said = Value::Array(turn.said);
            self.tell(&format!(
                r#"{{"type":"user","parent_tool_use_id":null,{next}"client_composed":true,"message":{{"role":"user","content":{said}}}}}"#
            ))?;
        }
        for (id, result) in turn.results {
            match taken(&mut self.waiting, &id) {
                Some(asked) => self.answer(&asked, &result)?,
                None => {
                    self.results.push((id, result));
                }
            }
        }
        self.reply(wait, reading)
    }

    /// The model's reply, read to its end or to its calls.
    fn reply(&mut self, wait: Wait<'_>, reading: &mut Reading<'_>) -> Result<Value, ChatError> {
        reading.attempt();
        let mut whole: Option<Whole> = None;
        // What it said in messages Claude Code went on from by itself.
        let mut before: Vec<Value> = vec![];
        let mut last = Value::Null;
        loop {
            let mut line = self.hear(wait)?;
            match line["type"].as_str() {
                Some("rate_limit_event") if line["rate_limit_info"]["isUsingOverage"] == true => {
                    return Err(ChatError::Unavailable(
                        "the Claude plan's limit is reached, and Claude Code went on into paid \
                         extra usage: stopped, so that nothing more is spent"
                            .into(),
                    ));
                }
                Some("stream_event") if line["parent_tool_use_id"].is_null() => {
                    let mut event = line["event"].take();
                    if event["type"] == "message_start" && whole.replace(Whole::default()).is_some()
                    {
                        // Claude Code asked again: what came of the reply so far is void.
                        reading.attempt();
                    }
                    reading.arrived(format!("data: {event}\n\n").as_bytes());
                    let ended = event["type"] == "message_stop";
                    if let Some(whole) = &mut whole {
                        whole.take(&mut event);
                    }
                    let Some(message) = whole.take_if(|_| ended).map(Whole::message) else {
                        continue;
                    };
                    if message["model"] == "<synthetic>" {
                        continue;
                    }
                    before.extend(words(&last));
                    last = message;
                    if called(&mut last) {
                        reading.ended();
                        return Ok(joined(before, last));
                    }
                }
                Some("result") => {
                    reading.ended();
                    return match line["is_error"] == true || last.is_null() {
                        true => Err(failed(&line)),
                        false => {
                            let said = words(&last).collect();
                            last["content"] = Value::Array(said);
                            Ok(joined(before, last))
                        }
                    };
                }
                Some(_) | None => {}
            }
        }
    }

    fn tell(&mut self, line: &str) -> Result<(), ChatError> {
        self.wire.tell(line).map_err(|error| {
            log::warn!("claude took no more: {error}");
            ended()
        })
    }

    /// Its next line that is not a request of its own, which is answered.
    fn hear(&mut self, wait: Wait<'_>) -> Result<Value, ChatError> {
        let since = Instant::now();
        loop {
            if wait.over() {
                return Err(ChatError::Unavailable("the request was stopped".into()));
            }
            if wait.until.is_some_and(|until| Instant::now() >= until) {
                return Err(ChatError::Unavailable(
                    "Claude Code did not answer in time".into(),
                ));
            }
            match self.wire.hear(LOOK) {
                Heard::Line(line) if line["type"] == "control_request" => self.asked(&line)?,
                Heard::Line(line) => return Ok(line),
                Heard::Nothing if since.elapsed() < SILENCE => {}
                Heard::Nothing => {
                    return Err(ChatError::Unavailable("Claude Code went silent".into()));
                }
                Heard::Ended => return Err(ended()),
            }
        }
    }

    /// A request of its own: a call to a tool, which may have to wait, or what an MCP server or the
    /// SDK is asked.
    fn asked(&mut self, line: &Value) -> Result<(), ChatError> {
        let message = &line["request"]["message"];
        let asked = (line["request_id"].clone(), message["id"].clone());
        if line["request"]["subtype"] != "mcp_message" {
            return self.tell(&format!(
                r#"{{"type":"control_response","response":{{"subtype":"error","request_id":{},"error":"not taken here"}}}}"#,
                asked.0
            ));
        }
        let result = match message["method"].as_str() {
            Some("tools/call") => {
                let id = message["params"]["_meta"]["claudecode/toolUseId"].as_str();
                let id = id.unwrap_or_default();
                let Some(result) = taken(&mut self.results, id) else {
                    self.waiting.push((id.to_string(), asked));
                    return Ok(());
                };
                result
            }
            Some("initialize") => self.server.clone(),
            Some("tools/list") => self.tools.clone(),
            Some(_) | None => "{}".into(),
        };
        self.answer(&asked, &result)
    }

    fn answer(&mut self, asked: &(Value, Value), result: &str) -> Result<(), ChatError> {
        let (request, id) = asked;
        self.tell(&format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":{request},"response":{{"mcp_response":{{"jsonrpc":"2.0","id":{id},"result":{result}}}}}}}}}"#
        ))
    }
}

/// What `held` has for the call `id`, taken out: a turn's calls are few.
fn taken<T>(held: &mut Vec<(String, T)>, id: &str) -> Option<T> {
    let at = held.iter().position(|(of, _)| of == id)?;
    Some(held.swap_remove(at).1)
}

/// Whether `message` ends in calls to the app's tools, which are given the names it knows them by.
/// A call to any other is left out: Claude Code answers it, and the model goes on.
fn called(message: &mut Value) -> bool {
    let calling = message["stop_reason"] == "tool_use";
    let Some(blocks) = message["content"].as_array_mut().filter(|_| calling) else {
        return false;
    };
    blocks.retain_mut(|block| {
        if block["type"] != "tool_use" {
            return true;
        }
        let name = block["name"]
            .as_str()
            .and_then(|name| name.strip_prefix(PREFIX));
        let Some(name) = name.map(Value::from) else {
            return false;
        };
        block["name"] = name;
        true
    });
    blocks.iter().any(|block| block["type"] == "tool_use")
}

/// The blocks of `message` a person reads.
fn words(message: &Value) -> impl Iterator<Item = Value> {
    let blocks = message["content"].as_array().into_iter().flatten();
    blocks.filter(|block| block["type"] != "tool_use").cloned()
}

fn joined(mut before: Vec<Value>, mut message: Value) -> Value {
    if let Some(blocks) = message["content"].as_array_mut() {
        before.append(blocks);
        *blocks = before;
    }
    message
}

/// Why a turn came to nothing, in Claude Code's words.
fn failed(result: &Value) -> ChatError {
    let errors = result["errors"].as_array().into_iter().flatten();
    let errors: Vec<&str> = errors.filter_map(Value::as_str).collect();
    let said = match result["result"].as_str().filter(|said| !said.is_empty()) {
        Some(said) => said.to_string(),
        None if errors.is_empty() => "it gave no answer".into(),
        None => errors.join("; "),
    };
    let long = said.to_lowercase().contains("too long");
    let said = format!("Claude Code: {said}");
    match long {
        true => ChatError::TooLong(said),
        false => ChatError::Unavailable(said),
    }
}

fn ended() -> ChatError {
    ChatError::Unavailable(
        "Claude Code ended before it answered: `claude update` brings one llx can speak to, and \
         `claude -p hello` shows what it says"
            .into(),
    )
}
