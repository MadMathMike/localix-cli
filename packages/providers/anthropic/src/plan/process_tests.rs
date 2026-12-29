use super::*;
use crate::testing::selection;

#[test]
fn no_key_and_no_other_host_reaches_claude_and_its_own_folder_does() {
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDECODE",
    ] {
        assert!(withheld(name), "{name}");
    }
    for name in ["CLAUDE_CONFIG_DIR", "PATH", "HOME"] {
        assert!(!withheld(name), "{name}");
    }
}

#[test]
fn the_level_goes_as_claude_code_names_it() {
    let given = |effort| {
        arguments(Some(&selection(
            "m",
            vec![Effort::Off, Effort::High],
            effort,
        )))
    };
    let has = |all: &[String], one: &str| all.iter().any(|given| given == one);
    assert!(has(&given(Effort::High), "--effort=high"));
    let off = given(Effort::Off);
    assert!(has(&off, "--thinking=disabled"), "{off:?}");
    assert!(
        !off.iter().any(|one| one.starts_with("--effort")),
        "{off:?}"
    );
    // Asked who it is signed in as, it is given no model.
    assert!(!arguments(None).iter().any(|one| one.starts_with("--model")));
}
