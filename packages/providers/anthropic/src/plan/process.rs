//! `claude` as a process: started with none of its own tools, settings or saved sessions, a line of
//! JSON told or heard at a time. It ends with what holds it: its stdin closes, then it is killed.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use contracts::catalog::{Effort, Selection};
use contracts::chat::ChatError;
use serde_json::Value;

/// The lines held for whoever reads them: past these `claude` waits (R3).
const LINES: usize = 1024;

/// What its own features would add to a conversation that is llx's to keep.
const QUIET: [(&str, &str); 5] = [
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("DISABLE_AUTO_COMPACT", "1"),
    ("ENABLE_TOOL_SEARCH", "false"),
    ("MAX_MCP_OUTPUT_TOKENS", "200000"),
];

/// What was heard within a wait.
#[derive(Debug)]
pub(crate) enum Heard {
    Line(Value),
    Nothing,
    /// It ended: nothing more will come.
    Ended,
}

/// `claude`, or what stands in for it in a test.
pub(crate) trait Wire: Send {
    /// `line`, a JSON text.
    fn tell(&mut self, line: &str) -> std::io::Result<()>;
    fn hear(&mut self, wait: Duration) -> Heard;
}

pub(crate) struct Process {
    child: Child,
    input: Option<ChildStdin>,
    lines: Option<Receiver<Value>>,
    reader: Option<JoinHandle<()>>,
}

impl Process {
    /// `claude` thinking with `selection`; `None`: only to be asked who it is signed in as.
    pub(crate) fn start(selection: Option<&Selection>) -> Result<Self, ChatError> {
        let mut command = Command::new("claude");
        command
            .args(arguments(selection))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(withheld) {
                command.env_remove(name);
            }
        }
        command.envs(QUIET);
        // A Ctrl-C at the terminal is llx's to take.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().map_err(|error| {
            let missing = error.kind() == std::io::ErrorKind::NotFound;
            ChatError::Unavailable(match missing {
                true => "Claude Code is not installed (no `claude` on the PATH): see \
                         https://code.claude.com, then run `claude auth login`"
                    .into(),
                false => format!("Claude Code did not start: {error}"),
            })
        })?;
        let (input, output) = (child.stdin.take(), child.stdout.take());
        let (told, lines) = sync_channel(LINES);
        // Held before the thread is started: whatever fails from here, the child ends with it.
        let mut process = Self {
            child,
            input,
            lines: Some(lines),
            reader: None,
        };
        let reading = move || {
            let Some(output) = output else { return };
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                // What is no JSON is a message for a person.
                if let Ok(line) = serde_json::from_str(&line)
                    && told.send(line).is_err()
                {
                    return;
                }
            }
        };
        let reader = Builder::new().name("llx-claude".into()).spawn(reading);
        process.reader = Some(reader.map_err(|error| {
            ChatError::Unavailable(format!("Claude Code could not be read: {error}"))
        })?);
        Ok(process)
    }
}

impl Wire for Process {
    fn tell(&mut self, line: &str) -> std::io::Result<()> {
        let input = (self.input.as_mut()).ok_or(std::io::ErrorKind::BrokenPipe)?;
        input.write_all(line.as_bytes())?;
        input.write_all(b"\n")?;
        input.flush()
    }

    fn hear(&mut self, wait: Duration) -> Heard {
        match self.lines.as_ref().map(|lines| lines.recv_timeout(wait)) {
            Some(Ok(line)) => Heard::Line(line),
            Some(Err(RecvTimeoutError::Timeout)) => Heard::Nothing,
            Some(Err(RecvTimeoutError::Disconnected)) | None => Heard::Ended,
        }
    }
}

impl Drop for Process {
    /// It has no tool of its own, so it started nothing that would outlive it. Its reader is let go
    /// of first, as it may be waiting for room.
    fn drop(&mut self) {
        self.input = None;
        self.lines = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Whether variable `name` is kept from `claude`: a key, another host or another account's token
/// would be billed instead of the plan, and what a Claude Code that runs llx set for itself is not
/// this one's. Where the person keeps their Claude Code is.
fn withheld(name: &str) -> bool {
    name.starts_with("ANTHROPIC_") || (name.starts_with("CLAUDE") && name != "CLAUDE_CONFIG_DIR")
}

fn arguments(selection: Option<&Selection>) -> Vec<String> {
    let mut all: Vec<String> = [
        "-p",
        "--input-format=stream-json",
        "--output-format=stream-json",
        "--verbose",
        "--include-partial-messages",
        "--no-session-persistence",
        "--setting-sources=",
        "--strict-mcp-config",
        "--tools=",
        "--permission-mode=dontAsk",
        "--allowedTools=mcp__llx__*",
    ]
    .map(String::from)
    .into();
    let Some(selection) = selection else {
        return all;
    };
    all.push(format!("--model={}", selection.model().id));
    let effort = match selection.effort() {
        Effort::Off if selection.model().efforts.is_empty() => return all,
        Effort::Off => {
            all.push("--thinking=disabled".into());
            return all;
        }
        Effort::Minimal | Effort::Low => Effort::Low,
        Effort::Max | Effort::Ultra => Effort::Max,
        level @ (Effort::Medium | Effort::High | Effort::XHigh) => level,
    };
    all.push("--thinking=adaptive".into());
    all.push("--thinking-display=summarized".into());
    all.push(format!("--effort={}", effort.name()));
    all
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
