//! The chat port over Claude Code: each conversation has a `claude` of its own, kept between its
//! requests, so the plan pays for its start once. One that no kept `claude` has seen the start of (a
//! new one, one that was cut shorter or gone back in, a copy) begins another, told all of it.

use std::sync::{Mutex, PoisonError};

use contracts::catalog::Selection;
use contracts::chat::{Chat, ChatError, Completion, Request};
use provider_kit::App;
use provider_kit::reading::{Piece, Reading};
use provider_kit::waiting::Wait;

use super::history::{mark, marks, since, whole};
use super::process::{Process, Wire};
use super::session::{Session, Turn};

/// The processes kept at most, of conversations that wait for nothing and of all: each is some
/// 200 MB. One whose calls are being done goes last.
const RESTING: usize = 3;
const KEPT: usize = 16;

type Start = dyn Fn(&Selection) -> Result<Box<dyn Wire>, ChatError> + Send + Sync;

/// A model `selection` names, asked through the person's own Claude Code.
pub struct ChatModel {
    app: App,
    selection: Selection,
    start: Box<Start>,
    kept: Mutex<Vec<Kept>>,
}

/// A `claude`, what it has seen of its conversation, and the calls that wait in it.
struct Kept {
    session: Session,
    tools: String,
    seen: Vec<u64>,
    pending: Vec<String>,
}

impl ChatModel {
    #[must_use]
    pub fn new(app: App, selection: Selection) -> Self {
        let start = |selection: &Selection| {
            Process::start(Some(selection)).map(|process| Box::new(process) as Box<dyn Wire>)
        };
        Self::over(app, selection, Box::new(start))
    }

    fn over(app: App, selection: Selection, start: Box<Start>) -> Self {
        Self {
            app,
            selection,
            start,
            kept: Mutex::default(),
        }
    }

    /// The kept `claude` that waits for what `request` says next, and that.
    fn resumed(&self, request: &Request, tools: &str, now: &[u64]) -> Option<(Kept, Turn)> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, turn) = kept.iter().enumerate().find_map(|(at, one)| {
            if one.tools != tools || !now.starts_with(&one.seen) {
                return None;
            }
            let model = self.selection.model();
            since(request, model, one.seen.len(), &one.pending).map(|turn| (at, turn))
        })?;
        Some((kept.remove(at), turn))
    }

    fn begun(&self, request: &Request, tools: String) -> Result<(Kept, Turn), ChatError> {
        let rules = request.rules().unwrap_or_default();
        let wire = (self.start)(&self.selection)?;
        let begun = Kept {
            session: Session::open(wire, self.app, rules, request.tools)?,
            tools,
            seen: vec![],
            pending: vec![],
        };
        Ok((begun, whole(request, self.selection.model())))
    }

    /// Keep `one` for its next request, the oldest let go when there are too many.
    fn keep(&self, one: Kept) {
        let mut let_go = vec![];
        {
            let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            kept.push(one);
            let resting = kept.iter().filter(|one| one.pending.is_empty()).count();
            if resting > RESTING
                && let Some(at) = kept.iter().position(|one| one.pending.is_empty())
            {
                let_go.push(kept.remove(at));
            }
            if kept.len() > KEPT {
                let_go.push(kept.remove(0));
            }
        }
        // Ended with no lock held (R6): each is waited for.
        drop(let_go);
    }
}

impl Chat for ChatModel {
    fn complete(&self, request: Request) -> Result<Completion, ChatError> {
        let asked = std::time::Instant::now();
        let shown = |piece: Piece<'_>| match piece {
            Piece::More(text) => request.words.more(text),
            Piece::Thought(text) => request.words.thought(text),
            // It says none.
            Piece::Pace(_) => {}
            Piece::Again => request.words.again(),
        };
        let mut reading = Reading::new(crate::stream::text, &shown);
        let unwanted = || request.words.unwanted();
        let wait = Wait {
            until: request.deadline,
            unwanted: Some(&unwanted),
            pausing: None,
        };
        let tools = format!("{:?}", request.tools);
        let now = marks(request.conversation);
        let (mut one, turn) = match self.resumed(&request, &tools, &now) {
            Some(resumed) => resumed,
            None => self.begun(&request, tools)?,
        };
        // One that fails is let go: the next request begins another.
        let message = one.session.turn(turn, wait, &mut reading)?;
        let millis = u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX);
        let model = &self.selection.model().id;
        let mut completion = crate::chat::read(&message, model, millis, request.tools)?;
        completion.usage.clocked(reading.clock(), 0);
        // Its thinking stays with its `claude`.
        completion.carried.clear();
        // A request with no tool is asked once (a title): nothing goes on from it.
        if !request.tools.is_empty() {
            one.seen = now;
            one.seen.push(mark(&completion.message()));
            one.pending = completion
                .calls
                .iter()
                .map(|call| call.id.clone())
                .collect();
            self.keep(one);
        }
        Ok(completion)
    }
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
