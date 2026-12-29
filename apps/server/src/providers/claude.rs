//! Anthropic's models on the person's Claude subscription, through their own Claude Code
//! (`anthropic::plan`): that it was chosen in `/login` is kept, as the plan's name alone. The sign-in
//! is Claude Code's own, and llx neither reads nor removes it.

use std::path::PathBuf;

use super::Provider;
use crate::app::APP;

fn kept(provider: &Provider) -> Option<PathBuf> {
    (provider.id() == "anthropic")
        .then(|| provider_kit::store::path(APP, "claude-plan"))
        .flatten()
}

/// The plan `/login` chose to use for `provider`, if it did.
pub(super) fn plan(provider: &Provider) -> Option<String> {
    provider_kit::store::read(&kept(provider)?)
}

/// Use the plan Claude Code is signed in to from now on; what was chosen, in words.
pub(crate) fn choose(provider: &Provider) -> Result<String, String> {
    let path = kept(provider).ok_or("no home directory")?;
    let plan = anthropic::plan::signed_in(APP)?;
    provider_kit::store::save(&path, &plan).map_err(|error| error.to_string())?;
    Ok(format!(
        "Using {plan} through your Claude Code: its limits are the plan's, and no API key is used."
    ))
}

/// Whether the plan was in use; Claude Code stays signed in.
pub(super) fn forget(provider: &Provider) -> std::io::Result<bool> {
    kept(provider).map_or(Ok(false), |path| provider_kit::store::remove(&path))
}
