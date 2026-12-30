//! A Claude subscription used through the person's own Claude Code: a `claude` that answers from a
//! script stands in for it, and keeps what it was started with and what it was told.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use crate::common::home::{Home, output, text};
use crate::common::model::Model;
use crate::common::term::{Term, key};

/// How long a screen is waited for.
const LONG: std::time::Duration = std::time::Duration::from_secs(20);

/// What every script starts with: its arguments and the keys it was given kept, `next` a line it is
/// told, `say` one it says, `event` one of its model's.
const HEAD: &str = r#"#!/bin/sh
log="$0.log"
echo "args $*" >> "$log"
echo "key ${ANTHROPIC_API_KEY:-none}" >> "$log"
next() { IFS= read -r line || exit 0; printf '%s\n' "$line" >> "$log"; }
say() { printf '%s\n' "$1"; }
event() { say "{\"type\":\"stream_event\",\"parent_tool_use_id\":null,\"event\":$1}"; }
account() {
  next
  say "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"1\",\"response\":{\"claude_code_version\":\"2.1.358\",\"account\":$1}}}"
}
start() { event '{"type":"message_start","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":2,"cache_read_input_tokens":40}}}'; }
stop() { event "{\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"$1\"},\"usage\":{\"output_tokens\":7}}"; event '{"type":"message_stop"}'; }
words() {
  event '{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}'
  event "{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"$1\"}}"
}
"#;

/// Signed in, a command asked for, then an answer.
const WORKS: &str = r#"
account '{"subscriptionType":"Claude Pro"}'
next
start
event '{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"mcp__llx__bash","input":{}}}'
event '{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"echo mar$((1+1))ker\"}"}}'
say '{"type":"control_request","request_id":"r7","request":{"subtype":"mcp_message","server_name":"llx","message":{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bash","arguments":{},"_meta":{"claudecode/toolUseId":"toolu_1"}}}}}'
stop tool_use
next
start
words 'All good.'
stop end_turn
say '{"type":"result","subtype":"success","is_error":false,"result":"All good."}'
next
"#;

/// A home whose `claude` runs `script`, and that `claude`'s path.
fn with_claude(home: &Home, script: &str) -> (String, PathBuf) {
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, format!("{HEAD}{script}")).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    (format!("{}:{path}", bin.display()), bin.join("claude.log"))
}

/// `/login` chose the plan before.
fn chosen(home: &Home) {
    let config = home.path().join("config/llx");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("claude-plan"), "Claude Pro").unwrap();
}

fn exec(home: &Home, path: &str) -> Command {
    let model = "claude-haiku-5-5";
    let args = ["exec", "--provider", "anthropic", "-m", model, "check it"];
    let mut command = home.llx(&args);
    command.env("PATH", path);
    command
}

#[test]
fn a_task_runs_on_the_plan_with_llxs_own_tools_and_never_with_a_key() {
    let home = Home::new();
    let (path, log) = with_claude(&home, WORKS);
    chosen(&home);
    // A key in the environment would be billed for each token: Claude Code is not given it.
    let out = output(exec(&home, &path).env("ANTHROPIC_API_KEY", "sk-ant-api03-billed"));
    let log = std::fs::read_to_string(log).unwrap();
    assert_eq!(out.status.code(), Some(0), "{}\n{log}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "All good.\n");
    assert!(log.contains("key none") && !log.contains("billed"), "{log}");
    let args = log.lines().next().unwrap();
    for given in [
        "--tools=",
        "--model=claude-haiku-5-5",
        "--no-session-persistence",
    ] {
        assert!(args.contains(given), "{given}: {args}");
    }
    let told: Vec<Value> = (log.lines())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let offered = told[0].pointer("/request/sdkMcpServerManifests/llx/toolsListResult/tools");
    let names: Vec<&Value> = (offered.unwrap().as_array().unwrap().iter())
        .map(|tool| &tool["name"])
        .collect();
    assert!(names.contains(&&Value::from("bash")), "{names:?}");
    // llx ran the command, and answered the call that waited for it in the same process.
    let result = "/response/response/mcp_response/result/content/0/text";
    let answer = told.iter().find_map(|line| line.pointer(result)?.as_str());
    assert!(answer.unwrap().contains("mar2ker"), "{told:?}");
}

#[test]
fn what_the_plan_pays_for_is_shown_with_no_money() {
    let home = Home::new();
    let (path, _) = with_claude(&home, WORKS);
    chosen(&home);
    let out = output(exec(&home, &path).arg("-v"));
    let shown = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{shown}");
    // Each turn, the closing rule and the agent's line are there, without a price.
    assert!(shown.contains("Worked for"), "{shown}");
    assert!(shown.contains("agent    claude-haiku-5-5"), "{shown}");
    assert!(!shown.contains("· $"), "{shown}");
    let report = output(&mut home.llx(&["spend"]));
    let report = text(&report.stdout);
    assert!(report.contains("2 requests"), "{report}");
    assert!(!report.contains('$'), "{report}");
}

#[test]
fn paid_extra_usage_ends_the_task_instead_of_spending_more() {
    let home = Home::new();
    let script = r#"
account '{"subscriptionType":"Claude Pro"}'
next
start
say '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","isUsingOverage":true}}'
words 'Paid for.'
stop end_turn
say '{"type":"result","subtype":"success","is_error":false,"result":"Paid for."}'
next
"#;
    let (path, _) = with_claude(&home, script);
    chosen(&home);
    let out = output(&mut exec(&home, &path));
    assert_ne!(out.status.code(), Some(0));
    assert!(
        text(&out.stderr).contains("extra usage"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_spent_plan_says_what_claude_code_says_of_it() {
    let home = Home::new();
    let script = r#"
account '{"subscriptionType":"Claude Pro"}'
next
say '{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"You have hit your limit · resets 3pm"}'
next
"#;
    let (path, _) = with_claude(&home, script);
    chosen(&home);
    let out = output(&mut exec(&home, &path));
    assert_ne!(out.status.code(), Some(0));
    assert!(
        text(&out.stderr).contains("resets 3pm"),
        "{}",
        text(&out.stderr)
    );
}

/// `/login` at Anthropic's ways, the plan taken, with `claude` running `script`.
fn login(script: &str) -> Term {
    let model = Model::start(vec![]);
    let bin = Home::new();
    let (path, _) = with_claude(&bin, script);
    let mut term = Term::spawn(&model, &[], &[("PATH", &path)]);
    term.wait_for("❯", LONG);
    term.type_text("/login").press(key::ENTER);
    term.wait_for("Search: ▏", LONG);
    term.type_text("anthropic");
    term.wait_for("❯ Anthropic", LONG);
    term.press(key::ENTER);
    term.wait_for("Use your Claude subscription, through Claude Code", LONG);
    term.press(key::DOWN).press(key::ENTER);
    term.wait_for_any(&["Login › Anthropic › Model", "Not signed in:"], LONG);
    term
}

#[test]
fn login_takes_the_plan_claude_code_is_signed_in_to_and_goes_on_to_its_models() {
    let term = login("account '{\"subscriptionType\":\"Claude Pro\"}'\nnext\n");
    let screen = term.wait_for("Login › Anthropic › Model", LONG);
    assert!(screen.contains("Claude Pro"), "{screen}");
    let config = term.home().join("config/llx");
    assert_eq!(
        std::fs::read_to_string(config.join("claude-plan")).unwrap(),
        "Claude Pro",
        "the plan's name, and nothing of the sign-in"
    );
}

#[test]
fn login_says_how_to_sign_claude_code_in_when_it_is_not() {
    let term = login("account '{\"tokenSource\":\"none\"}'\nnext\n");
    let screen = term.wait_for("claude auth login", LONG);
    assert!(screen.contains("Not signed in:"), "{screen}");
    assert!(!term.home().join("config/llx/claude-plan").exists());
}

#[test]
fn a_session_goes_on_in_the_claude_that_has_its_start_and_is_not_told_it_again() {
    let model = Model::start(vec![]);
    let home = Home::new();
    let answers = r#"
account '{"subscriptionType":"Claude Pro"}'
while next; do
  n=$((n+1))
  start
  words "Answer $n."
  stop end_turn
  say '{"type":"result","subtype":"success","is_error":false,"result":"Heard"}'
done
"#;
    let (path, log) = with_claude(&home, answers);
    chosen(&home);
    let config = home.path().join("config");
    let mut term = Term::spawn(
        &model,
        &["--provider", "anthropic", "-m", "claude-haiku-5-5"],
        &[
            ("PATH", &path),
            ("XDG_CONFIG_HOME", config.to_str().unwrap()),
        ],
    );
    term.wait_for("❯", LONG);
    term.type_text("the first thing").press(key::ENTER);
    term.wait_for("Answer 1.", LONG);
    term.type_text("the second thing").press(key::ENTER);
    // The same process answers: its second answer.
    let screen = term.wait_for("Answer 2.", LONG);
    // The footer has the tokens, and no money: the plan pays.
    assert!(screen.contains(" out") && !screen.contains('$'), "{screen}");
    let log = std::fs::read_to_string(&log).unwrap();
    let told = log.lines().find(|line| line.contains("the second thing"));
    let told = told.unwrap();
    assert!(!told.contains("the first thing"), "{told}");
}
