//! A Claude subscription, used through the person's own Claude Code: the `claude` they installed and
//! signed in to is run as it is, and spoken to as its Agent SDK does, over its stdin and stdout
//! ([`process`], [`session`]). It asks the model; the tools it offers are the app's own, whose calls
//! wait in it until the conversation has their results. llx never signs in to a Claude account,
//! never reads the sign-in Claude Code keeps, and never takes a token of one for a key: Anthropic's
//! terms leave those to its own apps (code.claude.com/docs/en/legal-and-compliance). The approach is
//! OpenCode's (its `claude-agent` provider, MIT).
//!
//! What it spends is the plan's: it is given no API key, which would be billed instead, and a plan
//! that goes on into paid extra usage ends the request.

use std::time::{Duration, Instant};

use contracts::chat::ChatError;
use provider_kit::App;
use provider_kit::waiting::Wait;

mod chat;
mod history;
mod process;
mod session;

pub use chat::ChatModel;

/// Why an account's token is not taken for a key.
pub const REFUSED: &str = "that is a Claude account's own token, which Anthropic allows in its own \
     apps alone; to use a subscription, choose Claude Code in /login";

/// How the tokens of a Claude account begin: access, refresh and web session.
const TOKENS: [&str; 3] = ["sk-ant-oat", "sk-ant-ort", "sk-ant-sid"];

/// How long `claude` may take to start and say who it is signed in as.
const STARTING: Duration = Duration::from_secs(30);

/// Whether `key` is a Claude account's token, not an API key.
#[must_use]
pub fn is_token(key: &str) -> bool {
    TOKENS.iter().any(|start| key.trim().starts_with(start))
}

/// The plan Claude Code is signed in to (`Claude Pro`), or what to do about it. No model is asked.
pub fn signed_in(app: App) -> Result<String, String> {
    let wire = process::Process::start(None).map_err(|error| error.to_string())?;
    let opened = session::Session::open(Box::new(wire), app, "", &[]);
    let wait = Wait::until(Some(Instant::now() + STARTING));
    opened
        .and_then(|mut session| session.plan(wait))
        .map_err(|error: ChatError| error.to_string())
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
